//! `AudioQueue` playback, on an SDL stream.
//!
//! A queue owns buffers the program fills and enqueues; the device consumes
//! them in order and hands each back through the output callback to be filled
//! again. Here a buffer is consumed when SDL's stream takes its bytes, so the
//! callback runs on SDL's audio thread rather than the run loop the program
//! named. SDL 3's own CoreAudio backend is the program this was written for,
//! and its callback only needs to be serialized, which SDL's thread is.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

const SUCCESS: i32 = 0;
const PARAM_ERR: i32 = -50;
/// `kAudio_UnimplementedError`.
const UNIMPLEMENTED: i32 = -4;
/// `kAudioQueueErr_InvalidBuffer`.
const INVALID_BUFFER: i32 = -66687;
/// `kAudioQueueErr_BufferEmpty`.
const BUFFER_EMPTY: i32 = -66686;
/// `kAudioQueueErr_InvalidProperty`.
const INVALID_PROPERTY: i32 = -66684;
/// `kAudioQueueErr_CannotStart`.
const CANNOT_START: i32 = -66681;
/// `kAudioQueueErr_InvalidDevice`.
const INVALID_DEVICE: i32 = -66680;
/// `kAudioQueueErr_BufferInQueue`.
const BUFFER_IN_QUEUE: i32 = -66679;
/// `kAudioFormatUnsupportedDataFormatError`, `'fmt?'`.
const UNSUPPORTED_FORMAT: i32 = i32::from_be_bytes(*b"fmt?");

/// `kAudioQueueProperty_CurrentDevice`.
const PROPERTY_CURRENT_DEVICE: u32 = u32::from_be_bytes(*b"aqcd");
/// `kAudioQueueProperty_ChannelLayout`.
const PROPERTY_CHANNEL_LAYOUT: u32 = u32::from_be_bytes(*b"aqcl");

/// `kAudioFormatLinearPCM` and the `AudioFormatFlags` that matter for it.
const FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const IS_FLOAT: u32 = 1 << 0;
const IS_BIG_ENDIAN: u32 = 1 << 1;
const IS_SIGNED_INTEGER: u32 = 1 << 2;
const IS_NON_INTERLEAVED: u32 = 1 << 5;

/// `AudioStreamBasicDescription`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Format {
    pub sample_rate: f64,
    pub format_id: u32,
    pub format_flags: u32,
    pub bytes_per_packet: u32,
    pub frames_per_packet: u32,
    pub bytes_per_frame: u32,
    pub channels_per_frame: u32,
    pub bits_per_channel: u32,
    pub reserved: u32,
}

const _: () = assert!(size_of::<Format>() == 40);

/// `AudioQueueBuffer`. The program writes `mAudioData` and `mAudioDataByteSize`
/// and reads the rest, so the layout is ABI.
#[repr(C)]
pub struct Buffer {
    pub capacity: u32,
    pub data: *mut c_void,
    pub byte_size: u32,
    pub user_data: *mut c_void,
    pub packet_description_capacity: u32,
    pub packet_descriptions: *mut c_void,
    pub packet_description_count: u32,
}

const _: () = assert!(size_of::<Buffer>() == 56);

/// `AudioQueueOutputCallback`: `(inUserData, inAQ, inBuffer)`.
pub type OutputCallback = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut Buffer);

/// The SDL spec a description asks for, or `None` for one SDL cannot name.
///
/// Refused rather than converted: a layout read as another plays as noise.
fn sdl_spec(format: &Format) -> Option<sdl3::AudioSpec> {
    if format.format_id != FORMAT_LINEAR_PCM
        || format.sample_rate <= 0.0
        || format.channels_per_frame == 0
    {
        return None;
    }
    let flags = format.format_flags;
    // One interleaved buffer is all `AudioQueueBuffer` has room for.
    if flags & IS_NON_INTERLEAVED != 0 && format.channels_per_frame > 1 {
        return None;
    }
    if format.bytes_per_frame != format.channels_per_frame * format.bits_per_channel / 8 {
        return None;
    }
    use sdl3::audio::format::*;
    let big = flags & IS_BIG_ENDIAN != 0;
    let sdl_format = match (
        flags & IS_FLOAT != 0,
        flags & IS_SIGNED_INTEGER != 0,
        format.bits_per_channel,
    ) {
        (true, _, 32) => [F32, F32BE][big as usize],
        (false, true, 32) => [S32, S32BE][big as usize],
        (false, true, 16) => [S16, S16BE][big as usize],
        (false, true, 8) => S8,
        (false, false, 8) => U8,
        _ => return None,
    };
    Some(sdl3::AudioSpec {
        format: sdl_format,
        channels: format.channels_per_frame as i32,
        freq: format.sample_rate as i32,
    })
}

/// `AudioStreamPacketDescription`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PacketDescription {
    start_offset: i64,
    variable_frames_in_packet: u32,
    data_byte_size: u32,
}

// The guest can write the header; only free the original allocations.
struct Allocation {
    header: *mut Buffer,
    data: *mut [u8],
    packets: *mut [PacketDescription],
}

// SAFETY: The queue serializes ownership transfers between the guest and SDL.
unsafe impl Send for Allocation {}
unsafe impl Sync for Allocation {}

impl Drop for Allocation {
    fn drop(&mut self) {
        // SAFETY: the original boxes, no longer queued or used by the callback.
        unsafe {
            drop(Box::from_raw(self.header));
            drop(Box::from_raw(self.data));
            drop(Box::from_raw(self.packets));
        }
    }
}

struct Enqueued {
    allocation: Arc<Allocation>,
    offset: usize,
    length: usize,
}

/// Where a buffer is on its trip through the queue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BufferState {
    /// Owned by the program: free to fill, enqueue or free.
    Idle,
    /// Waiting in `Queue::enqueued` for the device.
    Queued,
    /// Off the queue, with its bytes on their way into SDL. The program gets
    /// the buffer back, as `Idle`, just before its output callback runs.
    InCallback,
}

struct Slot {
    allocation: Arc<Allocation>,
    state: BufferState,
}

struct Queue {
    bytes_per_frame: u32,
    callback: OutputCallback,
    user_data: *mut c_void,
    /// Every buffer allocated on this queue, freed with it.
    buffers: Vec<Slot>,
    /// Buffers waiting for the device, in the order they were enqueued.
    enqueued: VecDeque<Enqueued>,
    running: bool,
    /// Irreversible once set: a disposal has retired this queue, so nothing
    /// that still holds its `Arc` may allocate, enqueue or start through it.
    disposing: bool,
}

// SAFETY: the buffers are this module's own allocations, and the callback is a
// host-callable pointer; all are behind the queue's mutex.
unsafe impl Send for Queue {}

impl Queue {
    fn slot_mut(&mut self, header: *mut Buffer) -> Option<&mut Slot> {
        self.buffers
            .iter_mut()
            .find(|slot| slot.allocation.header == header)
    }
}

/// SDL's stream handle; null once the queue is disposed.
struct StreamSlot(sdl3::AudioStream);

// SAFETY: SDL's handle, used only through `sdl3::audio` under the lock below.
unsafe impl Send for StreamSlot {}

/// A queue's two locks.
///
/// SDL runs `feed` with the stream's lock held, and `feed` takes `queue`. So no
/// SDL stream call may be made while `queue` is held; stream calls take
/// `stream` instead, which `feed` never does. The order is `stream`, then SDL's
/// lock, then `queue` innermost and never held across either.
struct Shared {
    queue: Mutex<Queue>,
    stream: Mutex<StreamSlot>,
}

static QUEUES: Mutex<Vec<(usize, Arc<Shared>)>> = Mutex::new(Vec::new());

fn queue_for(handle: *mut c_void) -> Option<Arc<Shared>> {
    QUEUES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(h, _)| *h == handle as usize)
        .map(|(_, q)| Arc::clone(q))
}

fn lock(queue: &Mutex<Queue>) -> std::sync::MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// The queue handle and stream whose `feed` this thread is inside.
    static FEEDING: std::cell::Cell<Option<(usize, sdl3::AudioStream)>> =
        const { std::cell::Cell::new(None) };
}

struct FeedingScope(Option<(usize, sdl3::AudioStream)>);

impl FeedingScope {
    fn enter(handle: usize, stream: sdl3::AudioStream) -> Self {
        Self(FEEDING.replace(Some((handle, stream))))
    }
}

impl Drop for FeedingScope {
    fn drop(&mut self) {
        FEEDING.set(self.0);
    }
}

fn inside_feed_of(handle: usize) -> bool {
    FEEDING.get().is_some_and(|(fed, _)| fed == handle)
}

/// Run `f` on the queue's stream, or `None` once the queue is disposed.
///
/// Inside the queue's own `feed` the stream is the one SDL passed in and the
/// stream lock is skipped: another thread may hold it while waiting for the
/// SDL lock that this thread already owns.
fn with_stream<T>(
    handle: *mut c_void,
    shared: &Shared,
    f: impl FnOnce(sdl3::AudioStream) -> T,
) -> Option<T> {
    if let Some((fed, stream)) = FEEDING.get()
        && fed == handle as usize
    {
        return Some(f(stream));
    }
    let slot = shared.stream.lock().unwrap_or_else(|e| e.into_inner());
    match slot.0.is_null() {
        true => None,
        false => Some(f(slot.0)),
    }
}

/// Return every waiting buffer to the program and stop feeding the device.
fn discard_enqueued(q: &mut Queue) {
    q.running = false;
    while let Some(item) = q.enqueued.pop_front() {
        if let Some(slot) = q.slot_mut(item.allocation.header) {
            slot.state = BufferState::Idle;
        }
    }
}

struct Next {
    item: Enqueued,
    callback: OutputCallback,
    user_data: *mut c_void,
    bytes_per_frame: u32,
}

/// The oldest waiting buffer, now `InCallback`; `None` if stopped or empty.
fn take_next(shared: &Shared) -> Option<Next> {
    let mut q = lock(&shared.queue);
    // Checked again for every buffer: a disposal that landed while the last
    // callback ran has already retired this queue.
    if q.disposing || !q.running {
        return None;
    }
    let item = q.enqueued.pop_front()?;
    if let Some(slot) = q.slot_mut(item.allocation.header) {
        slot.state = BufferState::InCallback;
    }
    Some(Next {
        item,
        callback: q.callback,
        user_data: q.user_data,
        bytes_per_frame: q.bytes_per_frame,
    })
}

/// Hand a buffer back to the program.
fn give_back(shared: &Shared, header: *mut Buffer) {
    if let Some(slot) = lock(&shared.queue).slot_mut(header) {
        slot.state = BufferState::Idle;
    }
}

/// The largest frame-aligned piece `SDL_PutAudioStreamData` can take.
///
/// Its length is a `c_int`, and a cut through a frame plays the halves of two
/// samples as one: the pieces are whole frames, which may be shorter than
/// `c_int::MAX`. `None` when one frame alone is wider than a `c_int`.
fn aligned_chunk(bytes_per_frame: u32) -> Option<usize> {
    let frame = bytes_per_frame as usize;
    if frame == 0 {
        return None;
    }
    match (std::ffi::c_int::MAX as usize) / frame * frame {
        0 => None,
        limit => Some(limit),
    }
}

/// Feed `bytes` to the stream in pieces `put` can express in a `c_int`.
///
/// A length that is not whole frames is refused rather than cut: SDL takes the
/// bytes it is given, and the device would play a partial frame as noise.
fn put_all(stream: sdl3::AudioStream, bytes: &[u8], bytes_per_frame: u32) -> bool {
    let Some(limit) = aligned_chunk(bytes_per_frame) else {
        return false;
    };
    if !bytes.len().is_multiple_of(bytes_per_frame as usize) {
        return false;
    }
    bytes.chunks(limit).all(|chunk| {
        // SAFETY: a stream this module opened, and a live slice.
        unsafe { sdl3::audio::put(stream, chunk) }
    })
}

/// Walk the waiting buffers, handing each to the device and then back to the
/// program through its callback.
///
/// `deliver` returns whether the device took the bytes; `false` ends the walk,
/// because everything after it would be played out of order.
fn pump(
    handle: *mut c_void,
    shared: &Shared,
    mut wanted: usize,
    mut deliver: impl FnMut(&[u8], u32) -> bool,
) {
    while wanted > 0 {
        // The item keeps the allocation alive through the guest callback, and
        // taking it re-checks that this queue has not been retired.
        let Some(Next {
            item,
            callback,
            user_data,
            bytes_per_frame,
        }) = take_next(shared)
        else {
            return;
        };
        // SAFETY: enqueue validated the range against the original allocation.
        let bytes = unsafe { &(&*item.allocation.data)[item.offset..item.offset + item.length] };
        let delivered = deliver(bytes, bytes_per_frame);
        wanted = wanted.saturating_sub(bytes.len());
        let header = item.allocation.header;
        // Idle before the callback: it may enqueue the buffer again.
        give_back(shared, header);
        // SAFETY: the program's own callback and cookie.
        unsafe { darwin::call_as_darwin!(callback(user_data, handle, header)) };
        if !delivered {
            coreaudio::trace(format_args!("AudioQueue {handle:p}: SDL refused data"), -1);
            return;
        }
    }
}

/// SDL's stream callback: hand it enqueued buffers until it has what it asked
/// for, giving each back to the program as it goes.
///
/// # Safety
///
/// `userdata` is the queue handle `AudioQueueNewOutput` opened the stream with.
unsafe extern "C" fn feed(
    userdata: *mut c_void,
    stream: sdl3::AudioStream,
    additional: i32,
    _total: i32,
) {
    let Some(shared) = queue_for(userdata) else {
        return;
    };
    let _scope = FeedingScope::enter(userdata as usize, stream);
    pump(
        userdata,
        &shared,
        additional.max(0) as usize,
        |bytes, frame| put_all(stream, bytes, frame),
    );
}

/// `OSStatus AudioQueueNewOutput(const AudioStreamBasicDescription *,
/// AudioQueueOutputCallback, void *, CFRunLoopRef, CFStringRef, UInt32,
/// AudioQueueRef *)`
///
/// # Safety
///
/// `format` must be readable and `out` writable.
pub unsafe extern "C" fn AudioQueueNewOutput(
    format: *const Format,
    callback: Option<OutputCallback>,
    user_data: *mut c_void,
    _run_loop: *mut c_void,
    _run_loop_mode: *mut c_void,
    _flags: u32,
    out: *mut *mut c_void,
) -> i32 {
    let (Some(callback), false, false) = (callback, format.is_null(), out.is_null()) else {
        return PARAM_ERR;
    };
    let format = unsafe { *format };
    let Some(spec) = sdl_spec(&format) else {
        coreaudio::trace(
            format_args!("AudioQueueNewOutput: unsupported format {format:?}"),
            UNSUPPORTED_FORMAT,
        );
        return UNSUPPORTED_FORMAT;
    };
    let shared = Arc::new(Shared {
        queue: Mutex::new(Queue {
            bytes_per_frame: format.bytes_per_frame,
            callback,
            user_data,
            buffers: Vec::new(),
            enqueued: VecDeque::new(),
            running: false,
            disposing: false,
        }),
        stream: Mutex::new(StreamSlot(std::ptr::null_mut())),
    });
    let handle = Arc::as_ptr(&shared) as *mut c_void;
    // SAFETY: `feed` has the callback's prototype; `handle` is a registry key
    // that `AudioQueueDispose` retires only after destroying the stream.
    let Some(stream) = (unsafe { sdl3::audio::open_playback(spec, Some(feed), handle) }) else {
        return INVALID_DEVICE;
    };
    shared.stream.lock().unwrap_or_else(|e| e.into_inner()).0 = stream;
    QUEUES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((handle as usize, shared));
    coreaudio::trace(
        format_args!("AudioQueueNewOutput {handle:p} {format:?}"),
        SUCCESS,
    );
    unsafe { *out = handle };
    SUCCESS
}

/// `AudioQueueNewInput`. Recording through a queue is not implemented, and a
/// program told there is no device carries on without one.
pub unsafe extern "C" fn AudioQueueNewInput(
    _format: *const Format,
    _callback: *mut c_void,
    _user_data: *mut c_void,
    _run_loop: *mut c_void,
    _run_loop_mode: *mut c_void,
    _flags: u32,
    _out: *mut *mut c_void,
) -> i32 {
    coreaudio::trace(
        format_args!("AudioQueueNewInput: unsupported"),
        INVALID_DEVICE,
    );
    INVALID_DEVICE
}

/// `OSStatus AudioQueueAllocateBuffer(AudioQueueRef, UInt32, AudioQueueBufferRef *)`
pub unsafe extern "C" fn AudioQueueAllocateBuffer(
    handle: *mut c_void,
    capacity: u32,
    out: *mut *mut Buffer,
) -> i32 {
    unsafe { AudioQueueAllocateBufferWithPacketDescriptions(handle, capacity, 0, out) }
}

pub unsafe extern "C" fn AudioQueueAllocateBufferWithPacketDescriptions(
    handle: *mut c_void,
    capacity: u32,
    packet_capacity: u32,
    out: *mut *mut Buffer,
) -> i32 {
    let Some(shared) = queue_for(handle) else {
        return PARAM_ERR;
    };
    if out.is_null() || capacity == 0 {
        return PARAM_ERR;
    }
    let data = Box::into_raw(vec![0u8; capacity as usize].into_boxed_slice());
    // SAFETY: PacketDescription consists entirely of integers.
    let packets = Box::into_raw(unsafe {
        Box::<[PacketDescription]>::new_zeroed_slice(packet_capacity as usize).assume_init()
    });
    let header = Box::into_raw(Box::new(Buffer {
        capacity,
        data: data.cast(),
        byte_size: 0,
        user_data: std::ptr::null_mut(),
        packet_description_capacity: packet_capacity,
        packet_descriptions: if packet_capacity == 0 {
            std::ptr::null_mut()
        } else {
            packets.cast()
        },
        packet_description_count: 0,
    }));
    // Published under the queue's own lock: a disposal that retired this queue
    // meanwhile drops the allocation just made instead of handing the program a
    // header it has already freed.
    let allocation = Arc::new(Allocation {
        header,
        data,
        packets,
    });
    let mut q = lock(&shared.queue);
    if q.disposing {
        return PARAM_ERR;
    }
    q.buffers.push(Slot {
        allocation,
        state: BufferState::Idle,
    });
    unsafe { *out = header };
    SUCCESS
}

/// `OSStatus AudioQueueFreeBuffer(AudioQueueRef, AudioQueueBufferRef)`
///
/// A buffer the device still holds is refused rather than freed under it.
pub unsafe extern "C" fn AudioQueueFreeBuffer(handle: *mut c_void, buffer: *mut Buffer) -> i32 {
    let Some(shared) = queue_for(handle) else {
        return PARAM_ERR;
    };
    let mut q = lock(&shared.queue);
    let Some(index) = q.buffers.iter().position(|s| s.allocation.header == buffer) else {
        return INVALID_BUFFER;
    };
    if q.buffers[index].state != BufferState::Idle {
        return BUFFER_IN_QUEUE;
    }
    q.buffers.remove(index);
    SUCCESS
}

/// `OSStatus AudioQueueEnqueueBuffer(AudioQueueRef, AudioQueueBufferRef, UInt32,
/// const AudioStreamPacketDescription *)`
///
/// Packet descriptions describe compressed formats, which no queue here takes.
pub unsafe extern "C" fn AudioQueueEnqueueBuffer(
    handle: *mut c_void,
    buffer: *mut Buffer,
    packet_count: u32,
    packets: *const c_void,
) -> i32 {
    unsafe {
        AudioQueueEnqueueBufferWithParameters(
            handle,
            buffer,
            packet_count,
            packets,
            0,
            0,
            0,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    }
}

pub unsafe extern "C" fn AudioQueueEnqueueBufferWithParameters(
    handle: *mut c_void,
    buffer: *mut Buffer,
    packet_count: u32,
    packets: *const c_void,
    trim_start: u32,
    trim_end: u32,
    event_count: u32,
    events: *const c_void,
    start: *const c_void,
    actual_start: *mut c_void,
) -> i32 {
    let Some(shared) = queue_for(handle) else {
        return PARAM_ERR;
    };
    let mut q = lock(&shared.queue);
    if q.disposing {
        return PARAM_ERR;
    }
    let Some(index) = q.buffers.iter().position(|s| s.allocation.header == buffer) else {
        return INVALID_BUFFER;
    };
    if q.buffers[index].state != BufferState::Idle {
        return BUFFER_IN_QUEUE;
    }
    let allocation = Arc::clone(&q.buffers[index].allocation);
    // SAFETY: one of this queue's buffers.
    let b = unsafe { &*buffer };
    if b.byte_size == 0 {
        return BUFFER_EMPTY;
    }
    if b.byte_size as usize > allocation.data.len()
        || b.data != allocation.data.cast()
        || b.packet_description_count as usize > allocation.packets.len()
        || (packet_count != 0 && packets.is_null())
        || (event_count != 0 && events.is_null())
    {
        return PARAM_ERR;
    }
    if packet_count != 0 || b.packet_description_count != 0 {
        return UNSUPPORTED_FORMAT;
    }
    if event_count != 0 || !start.is_null() || !actual_start.is_null() {
        return UNIMPLEMENTED;
    }
    let frame = q.bytes_per_frame as usize;
    let offset = trim_start as usize * frame;
    let Some(length) = (b.byte_size as usize)
        .checked_sub(offset)
        .and_then(|n| n.checked_sub(trim_end as usize * frame))
    else {
        return PARAM_ERR;
    };
    if length == 0 || !length.is_multiple_of(frame) {
        return PARAM_ERR;
    }
    q.buffers[index].state = BufferState::Queued;
    q.enqueued.push_back(Enqueued {
        allocation,
        offset,
        length,
    });
    SUCCESS
}

// SDL playback consumes buffers asynchronously and cannot render to a timestamp.
pub unsafe extern "C" fn AudioQueueSetOfflineRenderFormat(
    handle: *mut c_void,
    _format: *const Format,
    _layout: *const c_void,
) -> i32 {
    if queue_for(handle).is_none() {
        PARAM_ERR
    } else {
        UNIMPLEMENTED
    }
}

pub unsafe extern "C" fn AudioQueueOfflineRender(
    handle: *mut c_void,
    timestamp: *const c_void,
    buffer: *mut Buffer,
    _frames: u32,
) -> i32 {
    if queue_for(handle).is_none() || timestamp.is_null() || buffer.is_null() {
        return PARAM_ERR;
    }
    UNIMPLEMENTED
}

/// `OSStatus AudioQueueStart(AudioQueueRef, const AudioTimeStamp *)`
pub unsafe extern "C" fn AudioQueueStart(handle: *mut c_void, _start: *const c_void) -> i32 {
    let Some(shared) = queue_for(handle) else {
        return PARAM_ERR;
    };
    let started = with_stream(handle, &shared, |stream| {
        {
            let mut q = lock(&shared.queue);
            // A disposal that landed since this call took its `Arc` retires the
            // queue; resuming the stream it is tearing down is refused here.
            if q.disposing {
                return None;
            }
            q.running = true;
        }
        // SAFETY: the queue's own stream, held live by `with_stream`.
        let started = unsafe { sdl3::audio::resume(stream) };
        if !started {
            lock(&shared.queue).running = false;
        }
        Some(started)
    });
    match started {
        None | Some(None) => PARAM_ERR,
        Some(Some(true)) => SUCCESS,
        Some(Some(false)) => CANNOT_START,
    }
}

/// `OSStatus AudioQueuePause(AudioQueueRef)`
pub unsafe extern "C" fn AudioQueuePause(handle: *mut c_void) -> i32 {
    let Some(shared) = queue_for(handle) else {
        return PARAM_ERR;
    };
    let paused = with_stream(handle, &shared, |stream| {
        lock(&shared.queue).running = false;
        // SAFETY: the queue's own stream, held live by `with_stream`.
        unsafe { sdl3::audio::pause(stream) };
    });
    match paused {
        Some(()) => SUCCESS,
        None => PARAM_ERR,
    }
}

/// `OSStatus AudioQueueStop(AudioQueueRef, Boolean inImmediate)`
///
/// FIXME (ACCURACY): a deferred stop should play what is enqueued first; both
/// stop at once and drop it, which only shortens the tail of what was playing.
pub unsafe extern "C" fn AudioQueueStop(handle: *mut c_void, _immediate: u8) -> i32 {
    let Some(shared) = queue_for(handle) else {
        return PARAM_ERR;
    };
    let stopped = with_stream(handle, &shared, |stream| {
        discard_enqueued(&mut lock(&shared.queue));
        // SAFETY: the queue's own stream, held live by `with_stream`.
        unsafe {
            sdl3::audio::pause(stream);
            sdl3::audio::clear(stream);
        }
    });
    match stopped {
        Some(()) => SUCCESS,
        None => PARAM_ERR,
    }
}

/// `OSStatus AudioQueueFlush(AudioQueueRef)`. A flush pushes a codec's
/// remaining frames out; linear PCM has none held back.
pub unsafe extern "C" fn AudioQueueFlush(handle: *mut c_void) -> i32 {
    match queue_for(handle) {
        Some(_) => SUCCESS,
        None => PARAM_ERR,
    }
}

/// `OSStatus AudioQueueDispose(AudioQueueRef, Boolean inImmediate)`
pub unsafe extern "C" fn AudioQueueDispose(handle: *mut c_void, _immediate: u8) -> i32 {
    let shared = {
        let mut queues = QUEUES.lock().unwrap_or_else(|e| e.into_inner());
        let Some(index) = queues.iter().position(|(h, _)| *h == handle as usize) else {
            return PARAM_ERR;
        };
        queues.remove(index).1
    };
    // Retired before the stream goes, so that an operation already holding this
    // `Arc` finds the queue gone rather than enqueuing into a stream being
    // torn down under it.
    retire(&mut lock(&shared.queue));
    // Destroying a stream waits for its callback, which is this very call.
    if inside_feed_of(handle as usize) {
        std::thread::spawn(move || finish_dispose(&shared));
        return SUCCESS;
    }
    finish_dispose(&shared);
    SUCCESS
}

/// Mark the queue unuseable: no buffer is waiting, and none of the operations
/// that already hold the handle may commit.
fn retire(q: &mut Queue) {
    q.disposing = true;
    q.running = false;
    q.enqueued.clear();
    for slot in &mut q.buffers {
        slot.state = BufferState::Idle;
    }
}

/// Destroy the stream, then release the buffers.
///
/// The stream lock is held across the destroy so that no other operation
/// reaches the stream while it goes; `feed` never takes it, so the wait for a
/// running `feed` cannot deadlock.
fn finish_dispose(shared: &Shared) {
    let mut slot = shared.stream.lock().unwrap_or_else(|e| e.into_inner());
    let stream = std::mem::replace(&mut slot.0, std::ptr::null_mut());
    if !stream.is_null() {
        // SAFETY: the queue's own stream, taken out so it is destroyed once.
        unsafe { sdl3::audio::destroy(stream) };
    }
    drop(slot);
    let mut q = lock(&shared.queue);
    q.running = false;
    q.enqueued.clear();
    q.buffers.clear();
}

/// `OSStatus AudioQueueSetProperty(AudioQueueRef, AudioQueuePropertyID, const
/// void *, UInt32)`
///
/// The device and the channel layout are accepted and not acted on: a queue
/// plays to the host's default device, in the channel order SDL defines, which
/// is the one the program's interleaved data is in for mono and stereo.
pub unsafe extern "C" fn AudioQueueSetProperty(
    handle: *mut c_void,
    id: u32,
    _data: *const c_void,
    _size: u32,
) -> i32 {
    if queue_for(handle).is_none() {
        return PARAM_ERR;
    }
    let status = match id {
        PROPERTY_CURRENT_DEVICE | PROPERTY_CHANNEL_LAYOUT => SUCCESS,
        _ => INVALID_PROPERTY,
    };
    coreaudio::trace(
        format_args!(
            "AudioQueueSetProperty {handle:p} {}",
            coreaudio::trace_code(id)
        ),
        status,
    );
    status
}

exports::exports! {
    functions {
        "AudioQueueNewOutput" => AudioQueueNewOutput,
        "AudioQueueNewInput" => AudioQueueNewInput,
        "AudioQueueAllocateBuffer" => AudioQueueAllocateBuffer,
        "AudioQueueAllocateBufferWithPacketDescriptions" => AudioQueueAllocateBufferWithPacketDescriptions,
        "AudioQueueEnqueueBufferWithParameters" => AudioQueueEnqueueBufferWithParameters,
        "AudioQueueOfflineRender" => AudioQueueOfflineRender,
        "AudioQueueSetOfflineRenderFormat" => AudioQueueSetOfflineRenderFormat,
        "AudioQueueFreeBuffer" => AudioQueueFreeBuffer,
        "AudioQueueEnqueueBuffer" => AudioQueueEnqueueBuffer,
        "AudioQueueStart" => AudioQueueStart,
        "AudioQueuePause" => AudioQueuePause,
        "AudioQueueStop" => AudioQueueStop,
        "AudioQueueFlush" => AudioQueueFlush,
        "AudioQueueDispose" => AudioQueueDispose,
        "AudioQueueSetProperty" => AudioQueueSetProperty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn noop_callback(_: *mut c_void, _: *mut c_void, _: *mut Buffer) {}

    /// A queue with no SDL stream behind it, registered under its handle.
    fn test_queue() -> (*mut c_void, Arc<Shared>) {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                bytes_per_frame: 4,
                callback: noop_callback,
                user_data: std::ptr::null_mut(),
                buffers: Vec::new(),
                enqueued: VecDeque::new(),
                running: false,
                disposing: false,
            }),
            stream: Mutex::new(StreamSlot(std::ptr::null_mut())),
        });
        let handle = Arc::as_ptr(&shared) as *mut c_void;
        QUEUES
            .lock()
            .unwrap()
            .push((handle as usize, Arc::clone(&shared)));
        (handle, shared)
    }

    fn unregister(handle: *mut c_void) {
        QUEUES
            .lock()
            .unwrap()
            .retain(|(key, _)| *key != handle as usize);
    }

    /// A 16-byte buffer holding four frames, ready to enqueue.
    unsafe fn filled_buffer(handle: *mut c_void) -> *mut Buffer {
        let mut buffer = std::ptr::null_mut();
        unsafe {
            assert_eq!(AudioQueueAllocateBuffer(handle, 16, &mut buffer), SUCCESS);
            (*buffer).byte_size = 16;
        }
        buffer
    }

    unsafe fn enqueue(handle: *mut c_void, buffer: *mut Buffer) -> i32 {
        unsafe { AudioQueueEnqueueBuffer(handle, buffer, 0, std::ptr::null()) }
    }

    fn state_of(shared: &Shared, buffer: *mut Buffer) -> BufferState {
        lock(&shared.queue).slot_mut(buffer).expect("buffer").state
    }

    #[test]
    fn packet_storage_and_pcm_trims_belong_to_the_queue() {
        use std::ptr::{null, null_mut};
        let (handle, queue) = test_queue();
        let mut buffer = null_mut();
        unsafe {
            assert_eq!(
                AudioQueueAllocateBufferWithPacketDescriptions(handle, 24, 6, &mut buffer),
                SUCCESS
            );
            assert_eq!((*buffer).packet_description_capacity, 6);
            assert!(!(*buffer).packet_descriptions.is_null());
            (*buffer).byte_size = 24;
            assert_eq!(
                AudioQueueEnqueueBufferWithParameters(
                    handle,
                    buffer,
                    0,
                    null(),
                    1,
                    2,
                    0,
                    null(),
                    null(),
                    null_mut()
                ),
                SUCCESS
            );
            let item = lock(&queue.queue).enqueued.pop_front().unwrap();
            assert_eq!((item.offset, item.length), (4, 12));
            assert_eq!((*buffer).byte_size, 24);
            assert_eq!(
                AudioQueueSetOfflineRenderFormat(handle, null(), null()),
                UNIMPLEMENTED
            );
            // Taken off the queue by hand, so it is still marked queued.
            assert_eq!(AudioQueueFreeBuffer(handle, buffer), BUFFER_IN_QUEUE);
            give_back(&queue, buffer);
            assert_eq!(AudioQueueFreeBuffer(handle, buffer), SUCCESS);
        }
        unregister(handle);
    }

    #[test]
    fn enqueueing_a_queued_buffer_again_is_refused() {
        let (handle, shared) = test_queue();
        unsafe {
            let buffer = filled_buffer(handle);
            assert_eq!(enqueue(handle, buffer), SUCCESS);
            assert_eq!(enqueue(handle, buffer), BUFFER_IN_QUEUE);
            assert_eq!(lock(&shared.queue).enqueued.len(), 1);
        }
        unregister(handle);
    }

    #[test]
    fn freeing_a_queued_buffer_is_refused() {
        let (handle, shared) = test_queue();
        unsafe {
            let buffer = filled_buffer(handle);
            assert_eq!(enqueue(handle, buffer), SUCCESS);
            assert_eq!(AudioQueueFreeBuffer(handle, buffer), BUFFER_IN_QUEUE);
            assert_eq!(lock(&shared.queue).buffers.len(), 1);
        }
        unregister(handle);
    }

    #[test]
    fn a_buffer_goes_idle_queued_in_callback_idle() {
        let (handle, shared) = test_queue();
        unsafe {
            let buffer = filled_buffer(handle);
            assert_eq!(state_of(&shared, buffer), BufferState::Idle);
            assert_eq!(enqueue(handle, buffer), SUCCESS);
            assert_eq!(state_of(&shared, buffer), BufferState::Queued);

            lock(&shared.queue).running = true;
            let next = take_next(&shared).expect("a waiting buffer");
            assert_eq!(next.item.allocation.header, buffer);
            assert_eq!(state_of(&shared, buffer), BufferState::InCallback);
            assert_eq!(enqueue(handle, buffer), BUFFER_IN_QUEUE);
            assert_eq!(AudioQueueFreeBuffer(handle, buffer), BUFFER_IN_QUEUE);

            give_back(&shared, buffer);
            assert_eq!(state_of(&shared, buffer), BufferState::Idle);
            assert_eq!(enqueue(handle, buffer), SUCCESS);
        }
        unregister(handle);
    }

    #[test]
    fn nothing_is_taken_while_the_queue_is_stopped() {
        let (handle, shared) = test_queue();
        unsafe {
            let buffer = filled_buffer(handle);
            assert_eq!(enqueue(handle, buffer), SUCCESS);
            assert!(take_next(&shared).is_none());
            assert_eq!(state_of(&shared, buffer), BufferState::Queued);
        }
        unregister(handle);
    }

    #[test]
    fn discarding_the_queue_returns_its_buffers_to_idle() {
        let (handle, shared) = test_queue();
        unsafe {
            let buffer = filled_buffer(handle);
            assert_eq!(enqueue(handle, buffer), SUCCESS);
            discard_enqueued(&mut lock(&shared.queue));
            assert_eq!(state_of(&shared, buffer), BufferState::Idle);
            assert_eq!(enqueue(handle, buffer), SUCCESS);
        }
        unregister(handle);
    }

    /// A piece of a stream must be whole frames: cut one in half and the device
    /// plays the halves of two samples as one.
    #[test]
    fn sdl_chunks_are_whole_frames() {
        let limit = aligned_chunk(4).expect("four-byte frames fit");
        assert_eq!(limit, (std::ffi::c_int::MAX as usize) / 4 * 4);
        assert_eq!(limit % 4, 0);
        // Three-byte frames are aligned down, not up.
        let odd = aligned_chunk(3).expect("three-byte frames fit");
        assert_eq!(odd % 3, 0);
        assert!(odd + 3 > std::ffi::c_int::MAX as usize);

        // A single frame wider than a `c_int`, and a stream with no frames in
        // it, are both refused rather than approximated.
        assert_eq!(aligned_chunk(u32::MAX), None);
        assert_eq!(aligned_chunk(0), None);

        // A length that is not whole frames is refused before SDL sees it.
        assert!(!put_all(std::ptr::null_mut(), &[0u8; 10], 4));
        assert!(!put_all(std::ptr::null_mut(), &[0u8; 4], 0));
        assert!(!put_all(std::ptr::null_mut(), &[0u8; 4], u32::MAX));
    }

    #[test]
    fn concurrent_disposals_release_the_queue_once() {
        let (handle, _shared) = test_queue();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let address = handle as usize;
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    unsafe { AudioQueueDispose(address as *mut c_void, 1) }
                })
            })
            .collect();
        let mut statuses: Vec<i32> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        statuses.sort();
        assert_eq!(statuses, [PARAM_ERR, SUCCESS]);
        assert!(queue_for(handle).is_none());
    }

    /// A callback that disposes its own queue must not wait on itself: the
    /// stream is destroyed from another thread once the callback has returned.
    #[test]
    fn disposing_from_inside_the_callback_defers_the_destroy() {
        let (handle, shared) = test_queue();
        unsafe { filled_buffer(handle) };
        let _scope = FeedingScope::enter(handle as usize, std::ptr::null_mut());
        assert_eq!(unsafe { AudioQueueDispose(handle, 1) }, SUCCESS);
        assert!(queue_for(handle).is_none());
        for _ in 0..500 {
            if lock(&shared.queue).buffers.is_empty() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the deferred disposal never released the buffers");
    }

    /// An operation that already holds the handle must not commit to a queue a
    /// disposal has retired: its buffers are gone and its stream is going.
    #[test]
    fn an_operation_racing_a_disposal_cannot_commit() {
        let (handle, shared) = test_queue();
        let queued = unsafe { filled_buffer(handle) };
        assert_eq!(unsafe { enqueue(handle, queued) }, SUCCESS);
        // Still registered, as it is while a disposal finishes.
        retire(&mut lock(&shared.queue));

        let mut buffer = std::ptr::null_mut();
        unsafe {
            assert_eq!(AudioQueueAllocateBuffer(handle, 16, &mut buffer), PARAM_ERR);
            assert_eq!(enqueue(handle, queued), PARAM_ERR);
            assert_eq!(AudioQueueStart(handle, std::ptr::null()), PARAM_ERR);
        }
        assert!(buffer.is_null());
        let q = lock(&shared.queue);
        assert!(q.enqueued.is_empty());
        assert_eq!(q.buffers.len(), 1);
        assert_eq!(q.buffers[0].state, BufferState::Idle);
        drop(q);
        unregister(handle);
    }

    struct SelfDispose {
        calls: Mutex<Vec<usize>>,
        status: Mutex<i32>,
    }

    unsafe extern "C" fn dispose_on_first(
        ref_con: *mut c_void,
        queue: *mut c_void,
        buffer: *mut Buffer,
    ) {
        // SAFETY: the cookie the test installed on this queue.
        let state = unsafe { &*(ref_con as *const SelfDispose) };
        let first = {
            let mut calls = state.calls.lock().unwrap();
            calls.push(buffer as usize);
            calls.len() == 1
        };
        if first {
            // From inside `feed`, so the stream is destroyed by another thread.
            let status = unsafe { AudioQueueDispose(queue, 1) };
            *state.status.lock().unwrap() = status;
        }
    }

    /// A program that disposes its queue from the first of two callbacks must
    /// never be asked for the second: its buffers went with the queue.
    #[test]
    fn a_queue_disposed_in_its_first_callback_feeds_no_second_buffer() {
        let (handle, shared) = test_queue();
        let state = SelfDispose {
            calls: Mutex::new(Vec::new()),
            status: Mutex::new(PARAM_ERR),
        };
        unsafe {
            let first = filled_buffer(handle);
            let second = filled_buffer(handle);
            assert_eq!(enqueue(handle, first), SUCCESS);
            assert_eq!(enqueue(handle, second), SUCCESS);
        }
        {
            let mut q = lock(&shared.queue);
            q.callback = dispose_on_first;
            q.user_data = (&raw const state).cast_mut().cast();
            q.running = true;
        }

        let _scope = FeedingScope::enter(handle as usize, std::ptr::null_mut());
        let mut delivered = 0usize;
        pump(handle, &shared, 32, |bytes, _frame| {
            delivered += bytes.len();
            true
        });

        assert_eq!(delivered, 16);
        assert_eq!(state.calls.lock().unwrap().len(), 1);
        assert_eq!(*state.status.lock().unwrap(), SUCCESS);
        assert!(queue_for(handle).is_none());
        for _ in 0..500 {
            if lock(&shared.queue).buffers.is_empty() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the deferred disposal never released the buffers");
    }

    fn interleaved(flags: u32, bits: u32, channels: u32) -> Format {
        Format {
            sample_rate: 48000.0,
            format_id: FORMAT_LINEAR_PCM,
            format_flags: flags,
            bytes_per_packet: channels * bits / 8,
            frames_per_packet: 1,
            bytes_per_frame: channels * bits / 8,
            channels_per_frame: channels,
            bits_per_channel: bits,
            reserved: 0,
        }
    }

    #[test]
    fn maps_the_formats_sdl_offers_a_queue() {
        use sdl3::audio::format::*;
        let cases = [
            (IS_FLOAT, 32, F32),
            (IS_FLOAT | IS_BIG_ENDIAN, 32, F32BE),
            (IS_SIGNED_INTEGER, 32, S32),
            (IS_SIGNED_INTEGER, 16, S16),
            (IS_SIGNED_INTEGER | IS_BIG_ENDIAN, 16, S16BE),
            (IS_SIGNED_INTEGER, 8, S8),
            (0, 8, U8),
        ];
        for (flags, bits, want) in cases {
            let spec = sdl_spec(&interleaved(flags, bits, 2)).expect("mapped");
            assert_eq!((spec.format, spec.channels, spec.freq), (want, 2, 48000));
        }
    }

    #[test]
    fn refuses_layouts_a_queue_buffer_cannot_hold() {
        let planar = interleaved(IS_FLOAT | IS_NON_INTERLEAVED, 32, 2);
        assert!(sdl_spec(&planar).is_none());
        let unpacked = Format {
            bytes_per_frame: 12,
            ..interleaved(IS_SIGNED_INTEGER, 16, 2)
        };
        assert!(sdl_spec(&unpacked).is_none());
        let aac = Format {
            format_id: u32::from_be_bytes(*b"aac "),
            ..interleaved(IS_FLOAT, 32, 2)
        };
        assert!(sdl_spec(&aac).is_none());
    }
}
