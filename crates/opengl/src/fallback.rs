//! What the GL entry points do when no driver is open.
//!
//! On a host without a display SDL cannot load a GL library at all, and every
//! `gl*` import used to be refused by name. A guest that links OpenGL.framework
//! then fails before it reaches its own UI code. These wrappers are answered
//! either way: when SDL has a driver they pass the call straight through, and
//! when it has none they keep enough object and query state for a guest to
//! compile, link and issue draws without an error.
//!
//! The state is deliberately small - names, bindings, viewport/scissor and the
//! handful of queries a renderer asks before its first frame. Nothing is
//! rasterized; a draw call into a missing driver is a no-op.

use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, c_void};
use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, OnceLock};

use crate::driver::Entry;

/// Test builds force the driverless path so that fallback behavior is
/// exercised even on a host that has a GL driver.
#[cfg(test)]
static FORCE_FALLBACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn lookup<F: Copy>(entry: &Entry<F>) -> Option<F> {
    #[cfg(test)]
    if FORCE_FALLBACK.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    entry.get()
}

const ARRAY_BUFFER: u32 = 0x8892;
const ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
const TEXTURE_2D: u32 = 0x0DE1;
const TEXTURE_RECTANGLE: u32 = 0x84F5;
const TEXTURE_CUBE_MAP: u32 = 0x8513;
const TEXTURE0: u32 = 0x84C0;
const RENDERBUFFER: u32 = 0x8D41;
const FRAMEBUFFER: u32 = 0x8D40;
const READ_FRAMEBUFFER: u32 = 0x8CA8;
const DRAW_FRAMEBUFFER: u32 = 0x8CA9;

/// `GL_FRAMEBUFFER_UNSUPPORTED`: no renderer means no complete framebuffer.
const FRAMEBUFFER_UNSUPPORTED: u32 = 0x8CDD;
/// `GL_INVALID_VALUE`, raised for a PACK state no client read can honour.
const INVALID_VALUE: u32 = 0x0501;
/// `GL_INVALID_OPERATION`, raised when the PACK state cannot be confirmed.
const INVALID_OPERATION: u32 = 0x0502;
const PIXEL_PACK_BUFFER: u32 = 0x88EB;
const PIXEL_PACK_BUFFER_BINDING: u32 = 0x88ED;
/// `GL_ALREADY_SIGNALED` and `GL_WAIT_FAILED`, the only two fence results a
/// driverless fence can produce.
const ALREADY_SIGNALED: u32 = 0x911A;
const WAIT_FAILED: u32 = 0x911D;

/// Program and shader `pname`s.
const DELETE_STATUS: u32 = 0x8B80;
const COMPILE_STATUS: u32 = 0x8B81;
const LINK_STATUS: u32 = 0x8B82;
const VALIDATE_STATUS: u32 = 0x8B83;
const INFO_LOG_LENGTH: u32 = 0x8B84;
const ATTACHED_SHADERS: u32 = 0x8B85;
const ACTIVE_UNIFORMS: u32 = 0x8B86;
const ACTIVE_UNIFORM_MAX_LENGTH: u32 = 0x8B87;
const ACTIVE_ATTRIBUTES: u32 = 0x8B89;
const ACTIVE_ATTRIBUTE_MAX_LENGTH: u32 = 0x8B8A;
const SHADER_TYPE: u32 = 0x8B4F;
const CURRENT_PROGRAM: u32 = 0x8B8D;

/// `glGetIntegerv` `pname`s answered with fixed limits or tracked state.
const VIEWPORT: u32 = 0x0BA2;
const SCISSOR_BOX: u32 = 0x0C10;
const READ_BUFFER: u32 = 0x0C02;
const DRAW_BUFFER: u32 = 0x0C53;
const MAX_TEXTURE_SIZE: u32 = 0x0D33;
const MAX_VIEWPORT_DIMS: u32 = 0x0D3A;
const PACK_ALIGNMENT: u32 = 0x0D05;
const PACK_ROW_LENGTH: u32 = 0x0D02;
const PACK_SKIP_ROWS: u32 = 0x0D03;
const PACK_SKIP_PIXELS: u32 = 0x0D04;
const UNPACK_ROW_LENGTH: u32 = 0x0CF2;
const UNPACK_SKIP_ROWS: u32 = 0x0CF3;
const UNPACK_SKIP_PIXELS: u32 = 0x0CF4;
const UNPACK_ALIGNMENT: u32 = 0x0CF5;
const MAX_3D_TEXTURE_SIZE: u32 = 0x8073;
const MAX_ELEMENTS_VERTICES: u32 = 0x80E8;
const MAX_ELEMENTS_INDICES: u32 = 0x80E9;
const MAX_CUBE_MAP_TEXTURE_SIZE: u32 = 0x851C;
const MAX_TEXTURE_IMAGE_UNITS: u32 = 0x8872;
const MAX_VERTEX_ATTRIBS: u32 = 0x8869;
const MAX_DRAW_BUFFERS: u32 = 0x8824;
const MAX_RENDERBUFFER_SIZE: u32 = 0x84E8;
const ACTIVE_TEXTURE: u32 = 0x84E0;
const VERTEX_ARRAY_BINDING: u32 = 0x85B5;
const ARRAY_BUFFER_BINDING: u32 = 0x8894;
const ELEMENT_ARRAY_BUFFER_BINDING: u32 = 0x8895;
const DRAW_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
const RENDERBUFFER_BINDING: u32 = 0x8CA7;
const READ_FRAMEBUFFER_BINDING: u32 = 0x8CAA;
const TEXTURE_BINDING_2D: u32 = 0x8069;
const TEXTURE_BINDING_RECTANGLE: u32 = 0x84F6;
const TEXTURE_BINDING_CUBE_MAP: u32 = 0x8514;
const MAX_FRAGMENT_UNIFORM_COMPONENTS: u32 = 0x8B49;
const MAX_VERTEX_UNIFORM_COMPONENTS: u32 = 0x8B4A;
const MAX_VARYING_COMPONENTS: u32 = 0x8B4B;
const MAX_VERTEX_TEXTURE_IMAGE_UNITS: u32 = 0x8B4C;
const MAX_COMBINED_TEXTURE_IMAGE_UNITS: u32 = 0x8B4D;
const MAX_COLOR_ATTACHMENTS: u32 = 0x8CDF;
const MAX_SAMPLES: u32 = 0x8D57;
const MAX_SAMPLE_MASK_WORDS: u32 = 0x8D59;
const MAJOR_VERSION: u32 = 0x821B;
const MINOR_VERSION: u32 = 0x821C;
const NUM_EXTENSIONS: u32 = 0x821D;
const CONTEXT_PROFILE_MASK: u32 = 0x9126;

const MAX_TEXTURE_SIZE_VALUE: i32 = 16384;

#[derive(Default)]
struct Program {
    attached: Vec<u32>,
    linked: bool,
}

struct Shader {
    kind: u32,
    compiled: bool,
}

#[derive(Clone, Copy)]
enum Object {
    Buffer,
    Framebuffer,
    Renderbuffer,
    Texture,
    VertexArray,
}

struct State {
    next_name: u32,
    enabled: HashSet<u32>,
    buffers: HashSet<u32>,
    framebuffers: HashSet<u32>,
    renderbuffers: HashSet<u32>,
    textures: HashSet<u32>,
    vertex_arrays: HashSet<u32>,
    programs: HashMap<u32, Program>,
    shaders: HashMap<u32, Shader>,
    syncs: HashSet<usize>,
    bound_buffers: HashMap<u32, u32>,
    /// Per (active texture unit, target), as GL keeps them.
    bound_textures: HashMap<(u32, u32), u32>,
    draw_framebuffer: u32,
    read_framebuffer: u32,
    renderbuffer: u32,
    vertex_array: u32,
    active_texture: u32,
    current_program: u32,
    viewport: [i32; 4],
    scissor: [i32; 4],
    pixel_store: HashMap<u32, i32>,
    read_buffer: u32,
    draw_buffer: u32,
    /// The single GL error slot, cleared when `glGetError` reads it.
    error: u32,
}

impl State {
    fn new() -> Self {
        State {
            next_name: 1,
            enabled: HashSet::new(),
            buffers: HashSet::new(),
            framebuffers: HashSet::new(),
            renderbuffers: HashSet::new(),
            textures: HashSet::new(),
            vertex_arrays: HashSet::new(),
            programs: HashMap::new(),
            shaders: HashMap::new(),
            syncs: HashSet::new(),
            bound_buffers: HashMap::new(),
            bound_textures: HashMap::new(),
            draw_framebuffer: 0,
            read_framebuffer: 0,
            renderbuffer: 0,
            vertex_array: 0,
            active_texture: TEXTURE0,
            current_program: 0,
            viewport: [0; 4],
            scissor: [0; 4],
            pixel_store: HashMap::new(),
            read_buffer: 0x0405,
            draw_buffer: 0x0405,
            error: 0,
        }
    }

    /// A fresh object name. Zero is reserved for "none", as GL requires.
    fn name(&mut self) -> u32 {
        let name = self.next_name;
        self.next_name = self.next_name.wrapping_add(1).max(1);
        name
    }

    fn insert(&mut self, object: Object, name: u32) {
        match object {
            Object::Buffer => {
                self.buffers.insert(name);
            }
            Object::Framebuffer => {
                self.framebuffers.insert(name);
            }
            Object::Renderbuffer => {
                self.renderbuffers.insert(name);
            }
            Object::Texture => {
                self.textures.insert(name);
            }
            Object::VertexArray => {
                self.vertex_arrays.insert(name);
            }
        }
    }

    fn remove(&mut self, object: Object, name: u32) {
        match object {
            Object::Buffer => {
                self.buffers.remove(&name);
                self.bound_buffers.retain(|_, bound| *bound != name);
            }
            Object::Framebuffer => {
                self.framebuffers.remove(&name);
                if self.draw_framebuffer == name {
                    self.draw_framebuffer = 0;
                }
                if self.read_framebuffer == name {
                    self.read_framebuffer = 0;
                }
            }
            Object::Renderbuffer => {
                self.renderbuffers.remove(&name);
                if self.renderbuffer == name {
                    self.renderbuffer = 0;
                }
            }
            Object::Texture => {
                self.textures.remove(&name);
                self.bound_textures.retain(|_, bound| *bound != name);
            }
            Object::VertexArray => {
                self.vertex_arrays.remove(&name);
                if self.vertex_array == name {
                    self.vertex_array = 0;
                }
            }
        }
    }
}

/// The mirrored GL state of one context, borrowed under the table's lock.
struct StateGuard {
    table: std::sync::MutexGuard<'static, HashMap<usize, State>>,
    context: usize,
}

impl Deref for StateGuard {
    type Target = State;

    fn deref(&self) -> &State {
        self.table.get(&self.context).expect("state just inserted")
    }
}

impl DerefMut for StateGuard {
    fn deref_mut(&mut self) -> &mut State {
        self.table
            .get_mut(&self.context)
            .expect("state just inserted")
    }
}

fn states() -> &'static Mutex<HashMap<usize, State>> {
    static STATES: OnceLock<Mutex<HashMap<usize, State>>> = OnceLock::new();
    STATES.get_or_init(|| {
        appkit::opengl::register_context_destroy_hook(destroy_context_state);
        Mutex::new(HashMap::new())
    })
}

/// Drop a destroyed context's mirror so a reused address starts with GL's
/// initial state rather than the previous context's.
pub(crate) fn destroy_context_state(ctx: *mut c_void) {
    let mut table = states().lock().unwrap_or_else(|e| e.into_inner());
    table.remove(&(ctx as usize));
}

/// The current context, or zero where none is current. GL state is per
/// context: a mirror shared by every context answers another context's binds.
fn state() -> StateGuard {
    let mut table = states().lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: no arguments; the handle is this crate's or null.
    let context = unsafe { appkit::opengl::CGLGetCurrentContext() } as usize;
    table.entry(context).or_insert_with(State::new);
    StateGuard { table, context }
}

fn set_error(code: u32) {
    let mut state = state();
    if state.error == 0 {
        state.error = code;
    }
}

fn generate(count: i32, out: *mut u32, object: Object) {
    if out.is_null() || count <= 0 {
        return;
    }
    let mut state = state();
    for i in 0..count as usize {
        let name = state.name();
        state.insert(object, name);
        // SAFETY: the caller passed an array of `count` names, checked above.
        unsafe { *out.add(i) = name };
    }
}

/// # Safety
///
/// `names` is null or points to `count` readable names.
unsafe fn delete(count: i32, names: *const u32, object: Object) {
    if names.is_null() || count <= 0 {
        return;
    }
    // SAFETY: the caller's array of `count` names, checked above.
    let slice = unsafe { std::slice::from_raw_parts(names, count as usize) };
    let mut state = state();
    for &name in slice {
        state.remove(object, name);
    }
}

/// # Safety
///
/// `out` is null or writable for the number of words `pname` answers.
pub(crate) unsafe fn get_integerv(pname: u32, out: *mut i32) {
    if out.is_null() {
        return;
    }
    let state = state();
    let single = match pname {
        MAX_TEXTURE_SIZE | MAX_CUBE_MAP_TEXTURE_SIZE | MAX_RENDERBUFFER_SIZE => {
            MAX_TEXTURE_SIZE_VALUE
        }
        MAX_3D_TEXTURE_SIZE => 2048,
        MAX_ELEMENTS_VERTICES | MAX_ELEMENTS_INDICES => 65536,
        MAX_TEXTURE_IMAGE_UNITS => 16,
        MAX_VERTEX_TEXTURE_IMAGE_UNITS => 16,
        MAX_COMBINED_TEXTURE_IMAGE_UNITS => 32,
        MAX_VERTEX_ATTRIBS => 16,
        MAX_VERTEX_UNIFORM_COMPONENTS | MAX_FRAGMENT_UNIFORM_COMPONENTS => 1024,
        MAX_VARYING_COMPONENTS => 64,
        MAX_DRAW_BUFFERS | MAX_COLOR_ATTACHMENTS => 8,
        MAX_SAMPLES => 4,
        MAX_SAMPLE_MASK_WORDS => 1,
        // No driver means no GL context to report a version or profile for.
        MAJOR_VERSION | MINOR_VERSION | CONTEXT_PROFILE_MASK | NUM_EXTENSIONS => 0,
        ACTIVE_TEXTURE => state.active_texture as i32,
        CURRENT_PROGRAM => state.current_program as i32,
        VERTEX_ARRAY_BINDING => state.vertex_array as i32,
        ARRAY_BUFFER_BINDING => state.bound_buffers.get(&ARRAY_BUFFER).copied().unwrap_or(0) as i32,
        PIXEL_PACK_BUFFER_BINDING => state
            .bound_buffers
            .get(&PIXEL_PACK_BUFFER)
            .copied()
            .unwrap_or(0) as i32,
        ELEMENT_ARRAY_BUFFER_BINDING => state
            .bound_buffers
            .get(&ELEMENT_ARRAY_BUFFER)
            .copied()
            .unwrap_or(0) as i32,
        DRAW_FRAMEBUFFER_BINDING => state.draw_framebuffer as i32,
        READ_FRAMEBUFFER_BINDING => state.read_framebuffer as i32,
        RENDERBUFFER_BINDING => state.renderbuffer as i32,
        TEXTURE_BINDING_2D => state
            .bound_textures
            .get(&(state.active_texture, TEXTURE_2D))
            .copied()
            .unwrap_or(0) as i32,
        TEXTURE_BINDING_RECTANGLE => state
            .bound_textures
            .get(&(state.active_texture, TEXTURE_RECTANGLE))
            .copied()
            .unwrap_or(0) as i32,
        TEXTURE_BINDING_CUBE_MAP => state
            .bound_textures
            .get(&(state.active_texture, TEXTURE_CUBE_MAP))
            .copied()
            .unwrap_or(0) as i32,
        READ_BUFFER => state.read_buffer as i32,
        DRAW_BUFFER => state.draw_buffer as i32,
        PACK_ALIGNMENT | UNPACK_ALIGNMENT => state.pixel_store.get(&pname).copied().unwrap_or(4),
        PACK_ROW_LENGTH | PACK_SKIP_ROWS | PACK_SKIP_PIXELS | UNPACK_ROW_LENGTH
        | UNPACK_SKIP_ROWS | UNPACK_SKIP_PIXELS => {
            state.pixel_store.get(&pname).copied().unwrap_or(0)
        }
        VIEWPORT => {
            // SAFETY: `GL_VIEWPORT` answers four words.
            unsafe { write_ints(out, &state.viewport) };
            return;
        }
        SCISSOR_BOX => {
            // SAFETY: `GL_SCISSOR_BOX` answers four words.
            unsafe { write_ints(out, &state.scissor) };
            return;
        }
        MAX_VIEWPORT_DIMS => {
            // SAFETY: `GL_MAX_VIEWPORT_DIMS` answers two words.
            unsafe { write_ints(out, &[MAX_TEXTURE_SIZE_VALUE, MAX_TEXTURE_SIZE_VALUE]) };
            return;
        }
        _ => 0,
    };
    // SAFETY: a scalar query's one writable word.
    unsafe { *out = single };
}

/// # Safety
///
/// `out` is writable for `values.len()` words.
unsafe fn write_ints(out: *mut i32, values: &[i32]) {
    for (i, &value) in values.iter().enumerate() {
        // SAFETY: caller's buffer holds `values.len()` words.
        unsafe { *out.add(i) = value };
    }
}

/// # Safety
///
/// `out` is null or writable for one word.
unsafe fn write_program_query(program: u32, pname: u32, out: *mut i32) {
    if out.is_null() {
        return;
    }
    let state = state();
    let answer = match state.programs.get(&program) {
        Some(program) => match pname {
            LINK_STATUS => i32::from(program.linked),
            VALIDATE_STATUS => i32::from(program.linked),
            ATTACHED_SHADERS => program.attached.len() as i32,
            ACTIVE_UNIFORMS
            | ACTIVE_UNIFORM_MAX_LENGTH
            | ACTIVE_ATTRIBUTES
            | ACTIVE_ATTRIBUTE_MAX_LENGTH
            | INFO_LOG_LENGTH
            | DELETE_STATUS => 0,
            _ => 0,
        },
        None => 0,
    };
    // SAFETY: a scalar query's one writable word.
    unsafe { *out = answer };
}

/// # Safety
///
/// `out` is null or writable for one word.
unsafe fn write_shader_query(shader: u32, pname: u32, out: *mut i32) {
    if out.is_null() {
        return;
    }
    let state = state();
    let answer = match state.shaders.get(&shader) {
        Some(shader) => match pname {
            COMPILE_STATUS => i32::from(shader.compiled),
            SHADER_TYPE => shader.kind as i32,
            INFO_LOG_LENGTH | DELETE_STATUS => 0,
            _ => 0,
        },
        None => 0,
    };
    // SAFETY: a scalar query's one writable word.
    unsafe { *out = answer };
}

/// # Safety
///
/// The out-parameters are null or writable; `name` is null or points to
/// `buf_size` writable bytes.
unsafe fn write_active_info(
    buf_size: i32,
    length: *mut i32,
    size: *mut i32,
    kind: *mut u32,
    name: *mut c_char,
) {
    if !length.is_null() {
        // SAFETY: a writable word.
        unsafe { *length = 0 };
    }
    if !size.is_null() {
        // SAFETY: a writable word.
        unsafe { *size = 0 };
    }
    if !kind.is_null() {
        // SAFETY: a writable word.
        unsafe { *kind = 0 };
    }
    if !name.is_null() && buf_size > 0 {
        // SAFETY: room for one byte, checked above; an empty name.
        unsafe { *name = 0 };
    }
}

/// Bytes per pixel for the formats and types a renderer uses for readback.
fn pixel_bytes(format: u32, kind: u32) -> Option<usize> {
    let channels = match format {
        0x1903 | 0x1909 | 0x1906 => 1, // RED, LUMINANCE, ALPHA
        0x8227 | 0x190A => 2,          // RG, LUMINANCE_ALPHA
        0x1907 => 3,                   // RGB
        0x1908 | 0x80E1 => 4,          // RGBA, BGRA
        _ => return None,
    };
    let width = match kind {
        0x1401 => 1,                  // UNSIGNED_BYTE
        0x1403 | 0x140B => 2,         // UNSIGNED_SHORT, HALF_FLOAT
        0x1406 => 4,                  // FLOAT
        0x8367 if channels == 4 => 1, // UNSIGNED_INT_8_8_8_8_REV: 4 bytes total (1 per channel)
        _ => return None,
    };
    Some(channels * width)
}

/// The byte layout of one client-side readback, after `glPixelStorei`.
struct PixelLayout {
    /// Valid bytes in a row, excluding the alignment padding.
    row_bytes: usize,
    /// Bytes between the starts of two rows.
    stride: usize,
    skip: usize,
}

/// The PACK state that decides where a client-side readback may write.
struct PackState {
    alignment: i32,
    row_length: i32,
    skip_rows: i32,
    skip_pixels: i32,
    pbo: u32,
}

fn mirrored_pack_state(state: &State) -> PackState {
    PackState {
        alignment: state.pixel_store.get(&PACK_ALIGNMENT).copied().unwrap_or(4),
        row_length: state
            .pixel_store
            .get(&PACK_ROW_LENGTH)
            .copied()
            .unwrap_or(0),
        skip_rows: state.pixel_store.get(&PACK_SKIP_ROWS).copied().unwrap_or(0),
        skip_pixels: state
            .pixel_store
            .get(&PACK_SKIP_PIXELS)
            .copied()
            .unwrap_or(0),
        pbo: state
            .bound_buffers
            .get(&PIXEL_PACK_BUFFER)
            .copied()
            .unwrap_or(0),
    }
}

type ReadPixels = unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void);

/// A missing query alone does not prove that software owns the PACK state.
#[derive(Default, Clone, Copy)]
struct PackDriver {
    open: bool,
    logical: bool,
    native: bool,
    bind: bool,
    delete: bool,
    store_i: bool,
    store_f: bool,
    get: Option<unsafe extern "C" fn(u32, *mut i32)>,
    read: Option<ReadPixels>,
}

impl PackDriver {
    fn current() -> Self {
        #[cfg(test)]
        if FORCE_FALLBACK.load(std::sync::atomic::Ordering::Relaxed) {
            return Self::default();
        }
        static GET: Entry<unsafe extern "C" fn(u32, *mut i32)> =
            unsafe { Entry::new(c"glGetIntegerv") };
        Self {
            open: crate::driver::open(),
            logical: !unsafe { appkit::opengl::CGLGetCurrentContext() }.is_null(),
            native: !sdl3::video::gl_current_context().is_null(),
            bind: BIND_BUFFER_ENTRY.get().is_some(),
            delete: DELETE_BUFFERS_ENTRY.get().is_some(),
            store_i: PIXEL_STOREI_ENTRY.get().is_some(),
            store_f: PIXEL_STOREF_ENTRY.get().is_some(),
            get: GET.get(),
            read: READ_PIXELS_ENTRY.get(),
        }
    }

    fn confirms(self, pack: &PackState) -> bool {
        // Only a real driver with the same PBO can interpret an offset.
        if self.read.is_none() && pack.pbo != 0 {
            return false;
        }
        let capabilities = [
            self.open,
            self.logical,
            self.native,
            self.bind,
            self.delete,
            self.store_i,
            self.store_f,
        ];
        let Some(get) = self.get else {
            return self.read.is_none() && !capabilities.contains(&true);
        };
        if capabilities.contains(&false) {
            return false;
        }
        for (name, expected) in [
            (PIXEL_PACK_BUFFER_BINDING, pack.pbo as i32),
            (PACK_ALIGNMENT, pack.alignment),
            (PACK_ROW_LENGTH, pack.row_length),
            (PACK_SKIP_ROWS, pack.skip_rows),
            (PACK_SKIP_PIXELS, pack.skip_pixels),
        ] {
            let mut value = -1;
            // SAFETY: one writable word for a scalar query in the current context.
            unsafe { get(name, &mut value) };
            if value < 0 || value != expected {
                return false;
            }
        }
        true
    }

    unsafe fn read_pixels(self, rect: [i32; 4], format: u32, kind: u32, data: *mut c_void) {
        let [x, y, width, height] = rect;
        // Release the table lock before querying a potentially reentrant driver.
        let pack = mirrored_pack_state(&state());
        if !self.confirms(&pack) {
            set_error(INVALID_OPERATION);
        } else if let Some(real) = self.read {
            // SAFETY: the driver agrees on both the layout and the meaning of data.
            unsafe { real(x, y, width, height, format, kind, data) };
        } else if let Err(code) = unsafe { clear_pixels(&pack, width, height, format, kind, data) }
        {
            set_error(code);
        }
    }
}

/// Resolve PACK state into rows, refusing anything that cannot be computed.
fn pixel_layout(width: i32, height: i32, bytes: usize, pack: &PackState) -> Option<PixelLayout> {
    let alignment = pack.alignment;
    let row_length = pack.row_length;
    let skip_rows = pack.skip_rows;
    let skip_pixels = pack.skip_pixels;
    if !matches!(alignment, 1 | 2 | 4 | 8) || row_length < 0 || skip_rows < 0 || skip_pixels < 0 {
        return None;
    }
    let alignment = alignment as usize;
    // GL_PACK_ROW_LENGTH of zero means the read's own width. A shorter length
    // makes rows overlap, which is legal and is why rows are written apart.
    let columns = if row_length == 0 {
        width as usize
    } else {
        row_length as usize
    };
    let stride = columns.checked_mul(bytes)?.checked_add(alignment - 1)? & !(alignment - 1);
    let skip_row_bytes = (skip_rows as usize).checked_mul(stride)?;
    let skip_pixel_bytes = (skip_pixels as usize).checked_mul(bytes)?;
    let skip = skip_row_bytes.checked_add(skip_pixel_bytes)?;
    let row_bytes = (width as usize).checked_mul(bytes)?;
    let last_end = (height as usize - 1)
        .checked_mul(stride)?
        .checked_add(skip)?
        .checked_add(row_bytes)?;
    // Guard the span a guest can ask for with a few words of state.
    const LIMIT: usize = 64 * 1024 * 1024;
    (last_end <= LIMIT).then_some(PixelLayout {
        row_bytes,
        stride,
        skip,
    })
}

/// # Safety
///
/// `data` is null or points to a buffer sized for the confirmed client layout.
unsafe fn clear_pixels(
    pack: &PackState,
    width: i32,
    height: i32,
    format: u32,
    kind: u32,
    data: *mut c_void,
) -> Result<(), u32> {
    if data.is_null() || width <= 0 || height <= 0 {
        return Err(INVALID_VALUE);
    }
    let Some(bytes) = pixel_bytes(format, kind) else {
        return Err(INVALID_VALUE);
    };
    let Some(layout) = pixel_layout(width, height, bytes, pack) else {
        return Err(INVALID_VALUE);
    };
    let base = data.cast::<u8>();
    for row in 0..height as usize {
        let start = row
            .checked_mul(layout.stride)
            .and_then(|at| at.checked_add(layout.skip))
            .ok_or(INVALID_VALUE)?;
        // SAFETY: `start + row_bytes` is inside the span checked above, and
        // `base` is the guest's buffer of that layout. Padding is not touched.
        unsafe { base.add(start).write_bytes(0, layout.row_bytes) };
    }
    Ok(())
}

// --- Entry points not specialized elsewhere in the crate. -----------------

static ACTIVE_TEXTURE_ENTRY: Entry<unsafe extern "C" fn(u32)> =
    unsafe { Entry::new(c"glActiveTexture") };
unsafe extern "C" fn active_texture(texture: u32) {
    if let Some(real) = lookup(&ACTIVE_TEXTURE_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(texture) };
        return;
    }
    state().active_texture = texture;
}

static ATTACH_SHADER_ENTRY: Entry<unsafe extern "C" fn(u32, u32)> =
    unsafe { Entry::new(c"glAttachShader") };
unsafe extern "C" fn attach_shader(program: u32, shader: u32) {
    if let Some(real) = lookup(&ATTACH_SHADER_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(program, shader) };
        return;
    }
    if let Some(program) = state().programs.get_mut(&program)
        && !program.attached.contains(&shader)
    {
        program.attached.push(shader);
    }
}

static BIND_BUFFER_ENTRY: Entry<unsafe extern "C" fn(u32, u32)> =
    unsafe { Entry::new(c"glBindBuffer") };
/// Mirror a buffer binding in the current context, including after a driver
/// call, so a driverless readback cannot mistake a PBO offset for a pointer.
fn mirror_buffer_binding(target: u32, buffer: u32) {
    state().bound_buffers.insert(target, buffer);
}

unsafe extern "C" fn bind_buffer(target: u32, buffer: u32) {
    if let Some(real) = lookup(&BIND_BUFFER_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(target, buffer) };
        mirror_buffer_binding(target, buffer);
        return;
    }
    mirror_buffer_binding(target, buffer);
}

static BIND_RENDERBUFFER_ENTRY: Entry<unsafe extern "C" fn(u32, u32)> =
    unsafe { Entry::new(c"glBindRenderbuffer") };
unsafe extern "C" fn bind_renderbuffer(target: u32, renderbuffer: u32) {
    if let Some(real) = lookup(&BIND_RENDERBUFFER_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(target, renderbuffer) };
        return;
    }
    if target == RENDERBUFFER {
        state().renderbuffer = renderbuffer;
    }
}

pub(crate) fn bind_vertex_array_software(array: u32) {
    state().vertex_array = array;
}

static CHECK_FRAMEBUFFER_STATUS_ENTRY: Entry<unsafe extern "C" fn(u32) -> u32> =
    unsafe { Entry::new(c"glCheckFramebufferStatus") };
unsafe extern "C" fn check_framebuffer_status(target: u32) -> u32 {
    if let Some(real) = lookup(&CHECK_FRAMEBUFFER_STATUS_ENTRY) {
        // SAFETY: the guest's call, passed on.
        return unsafe { real(target) };
    }
    // FIXME (ACCURACY): there is no renderer to validate attachments with, so
    // claiming completeness would let a guest draw into a context that has no
    // framebuffer at all.
    FRAMEBUFFER_UNSUPPORTED
}

static CLIENT_WAIT_SYNC_ENTRY: Entry<unsafe extern "C" fn(*mut c_void, u32, u64) -> u32> =
    unsafe { Entry::new(c"glClientWaitSync") };
unsafe extern "C" fn client_wait_sync(sync: *mut c_void, flags: u32, timeout: u64) -> u32 {
    if let Some(real) = lookup(&CLIENT_WAIT_SYNC_ENTRY) {
        // SAFETY: the guest's call, passed on.
        return unsafe { real(sync, flags, timeout) };
    }
    if !sync.is_null() && state().syncs.contains(&(sync as usize)) {
        ALREADY_SIGNALED
    } else {
        WAIT_FAILED
    }
}

static COMPILE_SHADER_ENTRY: Entry<unsafe extern "C" fn(u32)> =
    unsafe { Entry::new(c"glCompileShader") };
unsafe extern "C" fn compile_shader(shader: u32) {
    if let Some(real) = lookup(&COMPILE_SHADER_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(shader) };
        return;
    }
    // FIXME (ACCURACY): no GLSL compiler is available without a driver. Leave
    // `GL_FALSE` in the query instead of claiming a source that was never
    // compiled succeeded.
    if let Some(shader) = state().shaders.get_mut(&shader) {
        shader.compiled = false;
    }
}

static CREATE_PROGRAM_ENTRY: Entry<unsafe extern "C" fn() -> u32> =
    unsafe { Entry::new(c"glCreateProgram") };
unsafe extern "C" fn create_program() -> u32 {
    if let Some(real) = lookup(&CREATE_PROGRAM_ENTRY) {
        // SAFETY: the guest's call, passed on.
        return unsafe { real() };
    }
    let mut state = state();
    let program = state.name();
    state.programs.insert(program, Program::default());
    program
}

static CREATE_SHADER_ENTRY: Entry<unsafe extern "C" fn(u32) -> u32> =
    unsafe { Entry::new(c"glCreateShader") };
unsafe extern "C" fn create_shader(kind: u32) -> u32 {
    if let Some(real) = lookup(&CREATE_SHADER_ENTRY) {
        // SAFETY: the guest's call, passed on.
        return unsafe { real(kind) };
    }
    let mut state = state();
    let shader = state.name();
    state.shaders.insert(
        shader,
        Shader {
            kind,
            compiled: false,
        },
    );
    shader
}

static DELETE_BUFFERS_ENTRY: Entry<unsafe extern "C" fn(i32, *const u32)> =
    unsafe { Entry::new(c"glDeleteBuffers") };
unsafe extern "C" fn delete_buffers(count: i32, buffers: *const u32) {
    // Deleting a bound pack buffer also restores the client pointer binding.
    // SAFETY: the guest's array of `count` names, before the driver can unmap it.
    unsafe { delete(count, buffers, Object::Buffer) };
    if let Some(real) = lookup(&DELETE_BUFFERS_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(count, buffers) };
    }
}

static DELETE_FRAMEBUFFERS_ENTRY: Entry<unsafe extern "C" fn(i32, *const u32)> =
    unsafe { Entry::new(c"glDeleteFramebuffers") };
unsafe extern "C" fn delete_framebuffers(count: i32, buffers: *const u32) {
    if let Some(real) = lookup(&DELETE_FRAMEBUFFERS_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(count, buffers) };
        return;
    }
    // SAFETY: the guest's array of `count` names.
    unsafe { delete(count, buffers, Object::Framebuffer) };
}

static DELETE_PROGRAM_ENTRY: Entry<unsafe extern "C" fn(u32)> =
    unsafe { Entry::new(c"glDeleteProgram") };
unsafe extern "C" fn delete_program(program: u32) {
    if let Some(real) = lookup(&DELETE_PROGRAM_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(program) };
        return;
    }
    let mut state = state();
    state.programs.remove(&program);
    if state.current_program == program {
        state.current_program = 0;
    }
}

static DELETE_RENDERBUFFERS_ENTRY: Entry<unsafe extern "C" fn(i32, *const u32)> =
    unsafe { Entry::new(c"glDeleteRenderbuffers") };
unsafe extern "C" fn delete_renderbuffers(count: i32, buffers: *const u32) {
    if let Some(real) = lookup(&DELETE_RENDERBUFFERS_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(count, buffers) };
        return;
    }
    // SAFETY: the guest's array of `count` names.
    unsafe { delete(count, buffers, Object::Renderbuffer) };
}

static DELETE_SHADER_ENTRY: Entry<unsafe extern "C" fn(u32)> =
    unsafe { Entry::new(c"glDeleteShader") };
unsafe extern "C" fn delete_shader(shader: u32) {
    if let Some(real) = lookup(&DELETE_SHADER_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(shader) };
        return;
    }
    state().shaders.remove(&shader);
}

static DELETE_SYNC_ENTRY: Entry<unsafe extern "C" fn(*mut c_void)> =
    unsafe { Entry::new(c"glDeleteSync") };
unsafe extern "C" fn delete_sync(sync: *mut c_void) {
    if let Some(real) = lookup(&DELETE_SYNC_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(sync) };
        return;
    }
    if sync.is_null() {
        return;
    }
    let mut state = state();
    if state.syncs.remove(&(sync as usize)) {
        // SAFETY: a box this module made and removed from the live set above.
        drop(unsafe { Box::from_raw(sync.cast::<u8>()) });
    }
}

/// # Safety
///
/// `arrays` is null or points to `count` readable names.
pub(crate) unsafe fn delete_vertex_arrays_software(count: i32, arrays: *const u32) {
    // SAFETY: the guest's array of `count` names.
    unsafe { delete(count, arrays, Object::VertexArray) };
}

static DISABLE_ENTRY: Entry<unsafe extern "C" fn(u32)> = unsafe { Entry::new(c"glDisable") };
unsafe extern "C" fn disable(cap: u32) {
    if let Some(real) = lookup(&DISABLE_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(cap) };
        return;
    }
    state().enabled.remove(&cap);
}

static DRAW_BUFFER_ENTRY: Entry<unsafe extern "C" fn(u32)> = unsafe { Entry::new(c"glDrawBuffer") };
unsafe extern "C" fn draw_buffer(buffer: u32) {
    if let Some(real) = lookup(&DRAW_BUFFER_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(buffer) };
        return;
    }
    state().draw_buffer = buffer;
}

static ENABLE_ENTRY: Entry<unsafe extern "C" fn(u32)> = unsafe { Entry::new(c"glEnable") };
unsafe extern "C" fn enable(cap: u32) {
    if let Some(real) = lookup(&ENABLE_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(cap) };
        return;
    }
    state().enabled.insert(cap);
}

static FENCE_SYNC_ENTRY: Entry<unsafe extern "C" fn(u32, u32) -> *mut c_void> =
    unsafe { Entry::new(c"glFenceSync") };
unsafe extern "C" fn fence_sync(condition: u32, flags: u32) -> *mut c_void {
    if let Some(real) = lookup(&FENCE_SYNC_ENTRY) {
        // SAFETY: the guest's call, passed on.
        return unsafe { real(condition, flags) };
    }
    let raw = Box::into_raw(Box::new(0_u8)).cast::<c_void>();
    state().syncs.insert(raw as usize);
    raw
}

static GEN_BUFFERS_ENTRY: Entry<unsafe extern "C" fn(i32, *mut u32)> =
    unsafe { Entry::new(c"glGenBuffers") };
unsafe extern "C" fn gen_buffers(count: i32, buffers: *mut u32) {
    if let Some(real) = lookup(&GEN_BUFFERS_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(count, buffers) };
        return;
    }
    generate(count, buffers, Object::Buffer);
}

static GEN_FRAMEBUFFERS_ENTRY: Entry<unsafe extern "C" fn(i32, *mut u32)> =
    unsafe { Entry::new(c"glGenFramebuffers") };
unsafe extern "C" fn gen_framebuffers(count: i32, buffers: *mut u32) {
    if let Some(real) = lookup(&GEN_FRAMEBUFFERS_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(count, buffers) };
        return;
    }
    generate(count, buffers, Object::Framebuffer);
}

static GEN_RENDERBUFFERS_ENTRY: Entry<unsafe extern "C" fn(i32, *mut u32)> =
    unsafe { Entry::new(c"glGenRenderbuffers") };
unsafe extern "C" fn gen_renderbuffers(count: i32, buffers: *mut u32) {
    if let Some(real) = lookup(&GEN_RENDERBUFFERS_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(count, buffers) };
        return;
    }
    generate(count, buffers, Object::Renderbuffer);
}

static GEN_TEXTURES_ENTRY: Entry<unsafe extern "C" fn(i32, *mut u32)> =
    unsafe { Entry::new(c"glGenTextures") };
unsafe extern "C" fn gen_textures(count: i32, textures: *mut u32) {
    if let Some(real) = lookup(&GEN_TEXTURES_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(count, textures) };
        return;
    }
    generate(count, textures, Object::Texture);
}

/// # Safety
///
/// `arrays` is null or writable for `count` names.
pub(crate) unsafe fn gen_vertex_arrays_software(count: i32, arrays: *mut u32) {
    generate(count, arrays, Object::VertexArray);
}

static GET_ACTIVE_ATTRIB_ENTRY: Entry<
    unsafe extern "C" fn(u32, u32, i32, *mut i32, *mut i32, *mut u32, *mut c_char),
> = unsafe { Entry::new(c"glGetActiveAttrib") };
unsafe extern "C" fn get_active_attrib(
    program: u32,
    index: u32,
    buf_size: i32,
    length: *mut i32,
    size: *mut i32,
    kind: *mut u32,
    name: *mut c_char,
) {
    if let Some(real) = lookup(&GET_ACTIVE_ATTRIB_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(program, index, buf_size, length, size, kind, name) };
        return;
    }
    // SAFETY: the guest's out-parameters, written empty.
    unsafe { write_active_info(buf_size, length, size, kind, name) };
}

static GET_ACTIVE_UNIFORM_ENTRY: Entry<
    unsafe extern "C" fn(u32, u32, i32, *mut i32, *mut i32, *mut u32, *mut c_char),
> = unsafe { Entry::new(c"glGetActiveUniform") };
unsafe extern "C" fn get_active_uniform(
    program: u32,
    index: u32,
    buf_size: i32,
    length: *mut i32,
    size: *mut i32,
    kind: *mut u32,
    name: *mut c_char,
) {
    if let Some(real) = lookup(&GET_ACTIVE_UNIFORM_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(program, index, buf_size, length, size, kind, name) };
        return;
    }
    // SAFETY: the guest's out-parameters, written empty.
    unsafe { write_active_info(buf_size, length, size, kind, name) };
}

static GET_ATTRIB_LOCATION_ENTRY: Entry<unsafe extern "C" fn(u32, *const c_char) -> i32> =
    unsafe { Entry::new(c"glGetAttribLocation") };
unsafe extern "C" fn get_attrib_location(program: u32, name: *const c_char) -> i32 {
    if let Some(real) = lookup(&GET_ATTRIB_LOCATION_ENTRY) {
        // SAFETY: the guest's call, passed on.
        return unsafe { real(program, name) };
    }
    -1
}

static GET_ERROR_ENTRY: Entry<unsafe extern "C" fn() -> u32> = unsafe { Entry::new(c"glGetError") };
unsafe extern "C" fn get_error() -> u32 {
    // A partial driver can have glGetError but no glReadPixels.
    let pending = std::mem::take(&mut state().error);
    if pending != 0 {
        return pending;
    }
    match lookup(&GET_ERROR_ENTRY) {
        // SAFETY: the guest's call, passed on.
        Some(real) => unsafe { real() },
        None => 0,
    }
}

static GET_PROGRAMIV_ENTRY: Entry<unsafe extern "C" fn(u32, u32, *mut i32)> =
    unsafe { Entry::new(c"glGetProgramiv") };
unsafe extern "C" fn get_programiv(program: u32, pname: u32, params: *mut i32) {
    if let Some(real) = lookup(&GET_PROGRAMIV_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(program, pname, params) };
        return;
    }
    // SAFETY: the guest's out-parameter.
    unsafe { write_program_query(program, pname, params) };
}

static GET_SHADERIV_ENTRY: Entry<unsafe extern "C" fn(u32, u32, *mut i32)> =
    unsafe { Entry::new(c"glGetShaderiv") };
unsafe extern "C" fn get_shaderiv(shader: u32, pname: u32, params: *mut i32) {
    if let Some(real) = lookup(&GET_SHADERIV_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(shader, pname, params) };
        return;
    }
    // SAFETY: the guest's out-parameter.
    unsafe { write_shader_query(shader, pname, params) };
}

static GET_UNIFORM_LOCATION_ENTRY: Entry<unsafe extern "C" fn(u32, *const c_char) -> i32> =
    unsafe { Entry::new(c"glGetUniformLocation") };
unsafe extern "C" fn get_uniform_location(program: u32, name: *const c_char) -> i32 {
    if let Some(real) = lookup(&GET_UNIFORM_LOCATION_ENTRY) {
        // SAFETY: the guest's call, passed on.
        return unsafe { real(program, name) };
    }
    -1
}

static IS_ENABLED_ENTRY: Entry<unsafe extern "C" fn(u32) -> u8> =
    unsafe { Entry::new(c"glIsEnabled") };
unsafe extern "C" fn is_enabled(cap: u32) -> u8 {
    if let Some(real) = lookup(&IS_ENABLED_ENTRY) {
        // SAFETY: the guest's call, passed on.
        return unsafe { real(cap) };
    }
    u8::from(state().enabled.contains(&cap))
}

static IS_SYNC_ENTRY: Entry<unsafe extern "C" fn(*mut c_void) -> u8> =
    unsafe { Entry::new(c"glIsSync") };
unsafe extern "C" fn is_sync(sync: *mut c_void) -> u8 {
    if let Some(real) = lookup(&IS_SYNC_ENTRY) {
        // SAFETY: the guest's call, passed on.
        return unsafe { real(sync) };
    }
    u8::from(!sync.is_null() && state().syncs.contains(&(sync as usize)))
}

static LINK_PROGRAM_ENTRY: Entry<unsafe extern "C" fn(u32)> =
    unsafe { Entry::new(c"glLinkProgram") };
unsafe extern "C" fn link_program(program: u32) {
    if let Some(real) = lookup(&LINK_PROGRAM_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(program) };
        return;
    }
    // FIXME (ACCURACY): a program cannot link without a renderer; report the
    // failure rather than handing a guest a program that never compiled.
    if let Some(program) = state().programs.get_mut(&program) {
        program.linked = false;
    }
}

static PIXEL_STOREI_ENTRY: Entry<unsafe extern "C" fn(u32, i32)> =
    unsafe { Entry::new(c"glPixelStorei") };
/// Mirror a driver's PACK setting in the current context.
fn mirror_pack_param(pname: u32, param: i32) {
    if matches!(
        pname,
        PACK_ALIGNMENT | PACK_ROW_LENGTH | PACK_SKIP_ROWS | PACK_SKIP_PIXELS
    ) {
        state().pixel_store.insert(pname, param);
    }
}

unsafe extern "C" fn pixel_storei(pname: u32, param: i32) {
    if let Some(real) = lookup(&PIXEL_STOREI_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(pname, param) };
        mirror_pack_param(pname, param);
        return;
    }
    state().pixel_store.insert(pname, param);
}

static PIXEL_STOREF_ENTRY: Entry<unsafe extern "C" fn(u32, f32)> =
    unsafe { Entry::new(c"glPixelStoref") };
unsafe extern "C" fn pixel_storef(pname: u32, param: f32) {
    // Integer pixel storage modes round to the nearest integer, not toward zero.
    let rounded = f64::from(param).round();
    if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&rounded) {
        set_error(INVALID_VALUE);
        return;
    }
    if let Some(real) = lookup(&PIXEL_STOREF_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(pname, param) };
        mirror_pack_param(pname, rounded as i32);
    } else {
        state().pixel_store.insert(pname, rounded as i32);
    }
}

static READ_BUFFER_ENTRY: Entry<unsafe extern "C" fn(u32)> = unsafe { Entry::new(c"glReadBuffer") };
unsafe extern "C" fn read_buffer(read: u32) {
    if let Some(real) = lookup(&READ_BUFFER_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(read) };
        return;
    }
    state().read_buffer = read;
}

static READ_PIXELS_ENTRY: Entry<ReadPixels> = unsafe { Entry::new(c"glReadPixels") };
unsafe extern "C" fn read_pixels(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    format: u32,
    kind: u32,
    data: *mut c_void,
) {
    // SAFETY: the guest supplies a pixel buffer or PBO offset for this layout.
    unsafe { PackDriver::current().read_pixels([x, y, width, height], format, kind, data) };
}

static SCISSOR_ENTRY: Entry<unsafe extern "C" fn(i32, i32, i32, i32)> =
    unsafe { Entry::new(c"glScissor") };
unsafe extern "C" fn scissor(x: i32, y: i32, width: i32, height: i32) {
    if let Some(real) = lookup(&SCISSOR_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(x, y, width, height) };
        return;
    }
    state().scissor = [x, y, width, height];
}

static USE_PROGRAM_ENTRY: Entry<unsafe extern "C" fn(u32)> = unsafe { Entry::new(c"glUseProgram") };
unsafe extern "C" fn use_program(program: u32) {
    if let Some(real) = lookup(&USE_PROGRAM_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(program) };
        return;
    }
    state().current_program = program;
}

static VIEWPORT_ENTRY: Entry<unsafe extern "C" fn(i32, i32, i32, i32)> =
    unsafe { Entry::new(c"glViewport") };
unsafe extern "C" fn viewport(x: i32, y: i32, width: i32, height: i32) {
    if let Some(real) = lookup(&VIEWPORT_ENTRY) {
        // SAFETY: the guest's call, passed on.
        unsafe { real(x, y, width, height) };
        return;
    }
    state().viewport = [x, y, width, height];
}

/// A GL call whose driverless behavior is a no-op, but which still binds when
/// the host driver lacks it or could not be loaded at all.
macro_rules! no_op {
    ($(#[$meta:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?), $cname:literal) => {
        $(#[$meta])*
        #[allow(unused_variables)]
        unsafe extern "C" fn $name($($arg: $ty),*) {
            static REAL: Entry<unsafe extern "C" fn($($ty),*)> =
                unsafe { Entry::new($cname) };
            if let Some(real) = lookup(&REAL) {
                // SAFETY: the guest's call, passed on.
                unsafe { real($($arg),*) };
            }
        }
    };
}

no_op!(blend_color(r: f32, g: f32, b: f32, a: f32), c"glBlendColor");
no_op!(blend_equation(mode: u32), c"glBlendEquation");
no_op!(blend_func(sfactor: u32, dfactor: u32), c"glBlendFunc");
no_op!(
    blit_framebuffer(
        sx0: i32,
        sy0: i32,
        sx1: i32,
        sy1: i32,
        dx0: i32,
        dy0: i32,
        dx1: i32,
        dy1: i32,
        mask: u32,
        filter: u32,
    ),
    c"glBlitFramebuffer"
);
no_op!(
    buffer_data(target: u32, size: i64, data: *const c_void, usage: u32),
    c"glBufferData"
);
no_op!(
    buffer_sub_data(target: u32, offset: i64, size: i64, data: *const c_void),
    c"glBufferSubData"
);
no_op!(clear(mask: u32), c"glClear");
no_op!(clear_color(r: f32, g: f32, b: f32, a: f32), c"glClearColor");
no_op!(clear_depth(depth: f64), c"glClearDepth");
no_op!(clear_stencil(stencil: i32), c"glClearStencil");
no_op!(cull_face(mode: u32), c"glCullFace");
no_op!(depth_func(func: u32), c"glDepthFunc");
no_op!(depth_mask(flag: u8), c"glDepthMask");
no_op!(depth_range(near: f64, far: f64), c"glDepthRange");
no_op!(
    disable_vertex_attrib_array(index: u32),
    c"glDisableVertexAttribArray"
);
no_op!(
    draw_arrays(mode: u32, first: i32, count: i32),
    c"glDrawArrays"
);
no_op!(
    enable_vertex_attrib_array(index: u32),
    c"glEnableVertexAttribArray"
);
no_op!(
    framebuffer_renderbuffer(
        target: u32,
        attachment: u32,
        renderbuffertarget: u32,
        renderbuffer: u32,
    ),
    c"glFramebufferRenderbuffer"
);
no_op!(
    framebuffer_texture_2d(target: u32, attachment: u32, textarget: u32, texture: u32, level: i32),
    c"glFramebufferTexture2D"
);
no_op!(front_face(mode: u32), c"glFrontFace");
no_op!(
    renderbuffer_storage(target: u32, internal_format: u32, width: i32, height: i32),
    c"glRenderbufferStorage"
);
no_op!(
    renderbuffer_storage_multisample(
        target: u32,
        samples: i32,
        internal_format: u32,
        width: i32,
        height: i32,
    ),
    c"glRenderbufferStorageMultisample"
);
no_op!(
    stencil_func(func: u32, reference: i32, mask: u32),
    c"glStencilFunc"
);
no_op!(stencil_mask(mask: u32), c"glStencilMask");
no_op!(
    stencil_op(sfail: u32, dpfail: u32, dppass: u32),
    c"glStencilOp"
);
no_op!(
    tex_parameteri(target: u32, pname: u32, param: i32),
    c"glTexParameteri"
);
no_op!(
    texture_range_apple(target: u32, length: i32, pointer: *const c_void),
    c"glTextureRangeAPPLE"
);
no_op!(
    uniform_1fv(location: i32, count: i32, value: *const f32),
    c"glUniform1fv"
);
no_op!(uniform_1i(location: i32, value: i32), c"glUniform1i");
no_op!(
    uniform_2fv(location: i32, count: i32, value: *const f32),
    c"glUniform2fv"
);
no_op!(
    uniform_3fv(location: i32, count: i32, value: *const f32),
    c"glUniform3fv"
);
no_op!(
    uniform_4fv(location: i32, count: i32, value: *const f32),
    c"glUniform4fv"
);
no_op!(
    uniform_matrix_4fv(location: i32, count: i32, transpose: u8, value: *const f32),
    c"glUniformMatrix4fv"
);
no_op!(
    vertex_attrib_pointer(
        index: u32,
        size: i32,
        kind: u32,
        normalized: u8,
        stride: i32,
        pointer: *const c_void,
    ),
    c"glVertexAttribPointer"
);

// --- Helpers shared with the specialized wrappers in surface.rs and profile.rs.

pub(crate) fn bind_texture(target: u32, texture: u32) {
    let mut state = state();
    let unit = state.active_texture;
    state.bound_textures.insert((unit, target), texture);
}

/// # Safety
///
/// `textures` is null or points to `count` readable names.
pub(crate) unsafe fn delete_textures(count: i32, textures: *const u32) {
    // SAFETY: the guest's array of `count` names.
    unsafe { delete(count, textures, Object::Texture) };
}

pub(crate) fn bind_framebuffer(target: u32, framebuffer: u32) {
    let mut state = state();
    match target {
        READ_FRAMEBUFFER => state.read_framebuffer = framebuffer,
        DRAW_FRAMEBUFFER => state.draw_framebuffer = framebuffer,
        FRAMEBUFFER => {
            state.draw_framebuffer = framebuffer;
            state.read_framebuffer = framebuffer;
        }
        _ => {}
    }
}

/// The address of this module's wrapper for the bare C name `name`.
pub fn address(name: &str) -> Option<u64> {
    let f = match name {
        "glActiveTexture" => active_texture as *const (),
        "glAttachShader" => attach_shader as *const (),
        "glBindBuffer" => bind_buffer as *const (),
        "glBindRenderbuffer" => bind_renderbuffer as *const (),
        "glBlendColor" => blend_color as *const (),
        "glBlendEquation" => blend_equation as *const (),
        "glBlendFunc" => blend_func as *const (),
        "glBlitFramebuffer" => blit_framebuffer as *const (),
        "glBufferData" => buffer_data as *const (),
        "glBufferSubData" => buffer_sub_data as *const (),
        "glCheckFramebufferStatus" => check_framebuffer_status as *const (),
        "glClear" => clear as *const (),
        "glClearColor" => clear_color as *const (),
        "glClearDepth" => clear_depth as *const (),
        "glClearStencil" => clear_stencil as *const (),
        "glClientWaitSync" => client_wait_sync as *const (),
        "glCompileShader" => compile_shader as *const (),
        "glCreateProgram" => create_program as *const (),
        "glCreateShader" => create_shader as *const (),
        "glCullFace" => cull_face as *const (),
        "glDeleteBuffers" => delete_buffers as *const (),
        "glDeleteFramebuffers" => delete_framebuffers as *const (),
        "glDeleteProgram" => delete_program as *const (),
        "glDeleteRenderbuffers" => delete_renderbuffers as *const (),
        "glDeleteShader" => delete_shader as *const (),
        "glDeleteSync" => delete_sync as *const (),
        "glDepthFunc" => depth_func as *const (),
        "glDepthMask" => depth_mask as *const (),
        "glDepthRange" => depth_range as *const (),
        "glDisable" => disable as *const (),
        "glDisableVertexAttribArray" => disable_vertex_attrib_array as *const (),
        "glDrawArrays" => draw_arrays as *const (),
        "glDrawBuffer" => draw_buffer as *const (),
        "glEnable" => enable as *const (),
        "glEnableVertexAttribArray" => enable_vertex_attrib_array as *const (),
        "glFenceSync" => fence_sync as *const (),
        "glFramebufferRenderbuffer" => framebuffer_renderbuffer as *const (),
        "glFramebufferTexture2D" => framebuffer_texture_2d as *const (),
        "glFrontFace" => front_face as *const (),
        "glGenBuffers" => gen_buffers as *const (),
        "glGenFramebuffers" => gen_framebuffers as *const (),
        "glGenRenderbuffers" => gen_renderbuffers as *const (),
        "glGenTextures" => gen_textures as *const (),
        "glGetActiveAttrib" => get_active_attrib as *const (),
        "glGetActiveUniform" => get_active_uniform as *const (),
        "glGetAttribLocation" => get_attrib_location as *const (),
        "glGetError" => get_error as *const (),
        "glGetProgramiv" => get_programiv as *const (),
        "glGetShaderiv" => get_shaderiv as *const (),
        "glGetUniformLocation" => get_uniform_location as *const (),
        "glIsEnabled" => is_enabled as *const (),
        "glIsSync" => is_sync as *const (),
        "glLinkProgram" => link_program as *const (),
        "glPixelStoref" => pixel_storef as *const (),
        "glPixelStorei" => pixel_storei as *const (),
        "glReadBuffer" => read_buffer as *const (),
        "glReadPixels" => read_pixels as *const (),
        "glRenderbufferStorage" => renderbuffer_storage as *const (),
        "glRenderbufferStorageMultisample" => renderbuffer_storage_multisample as *const (),
        "glScissor" => scissor as *const (),
        "glStencilFunc" => stencil_func as *const (),
        "glStencilMask" => stencil_mask as *const (),
        "glStencilOp" => stencil_op as *const (),
        "glTexParameteri" => tex_parameteri as *const (),
        "glTextureRangeAPPLE" => texture_range_apple as *const (),
        "glUniform1fv" => uniform_1fv as *const (),
        "glUniform1i" => uniform_1i as *const (),
        "glUniform2fv" => uniform_2fv as *const (),
        "glUniform3fv" => uniform_3fv as *const (),
        "glUniform4fv" => uniform_4fv as *const (),
        "glUniformMatrix4fv" => uniform_matrix_4fv as *const (),
        "glUseProgram" => use_program as *const (),
        "glVertexAttribPointer" => vertex_attrib_pointer as *const (),
        "glViewport" => viewport as *const (),
        _ => return None,
    };
    Some(f as usize as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    /// The state is shared by the process, so tests that mutate it take this
    /// lock, start from a clean slate and force the driverless path.
    struct Fresh {
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for Fresh {
        fn drop(&mut self) {
            FORCE_FALLBACK.store(false, Ordering::Relaxed);
        }
    }

    fn fresh() -> Fresh {
        static TEST_LOCK: Mutex<()> = Mutex::new(());
        let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        FORCE_FALLBACK.store(true, Ordering::Relaxed);
        *state() = State::new();
        Fresh { _guard: guard }
    }

    #[test]
    fn names_are_nonzero_unique_and_deletable() {
        let _guard = fresh();
        // SAFETY: the wrappers write only through pointers this test owns.
        unsafe {
            let mut buffers = [0_u32; 3];
            gen_buffers(3, buffers.as_mut_ptr());
            assert!(buffers.iter().all(|&name| name != 0));
            let mut unique = buffers.to_vec();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), 3);
            let mut more = [0_u32; 2];
            gen_buffers(2, more.as_mut_ptr());
            assert!(buffers.iter().all(|name| !more.contains(name)));

            let before = state().buffers.len();
            delete_buffers(1, buffers.as_ptr());
            assert_eq!(state().buffers.len(), before - 1);

            // Null and non-positive counts write nothing.
            let next = state().next_name;
            gen_buffers(2, std::ptr::null_mut());
            let mut zero = [7_u32; 2];
            gen_buffers(0, zero.as_mut_ptr());
            gen_buffers(-1, zero.as_mut_ptr());
            assert_eq!(zero, [7, 7]);
            assert_eq!(state().next_name, next);
        }
    }

    #[test]
    fn generated_names_land_in_their_own_tables() {
        let _guard = fresh();
        // SAFETY: the wrappers write only through pointers this test owns.
        unsafe {
            let mut name = [0_u32; 1];
            gen_framebuffers(1, name.as_mut_ptr());
            let framebuffer = name[0];
            gen_renderbuffers(1, name.as_mut_ptr());
            let renderbuffer = name[0];
            gen_textures(1, name.as_mut_ptr());
            let texture = name[0];
            gen_vertex_arrays_software(1, name.as_mut_ptr());
            let vertex_array = name[0];

            {
                let state = state();
                assert!(state.framebuffers.contains(&framebuffer));
                assert!(state.renderbuffers.contains(&renderbuffer));
                assert!(state.textures.contains(&texture));
                assert!(state.vertex_arrays.contains(&vertex_array));
            }

            delete_framebuffers(1, &framebuffer);
            delete_renderbuffers(1, &renderbuffer);
            delete_vertex_arrays_software(1, &vertex_array);
            delete_textures(1, &texture);
            let state = state();
            assert!(state.framebuffers.is_empty());
            assert!(state.renderbuffers.is_empty());
            assert!(state.textures.is_empty());
            assert!(state.vertex_arrays.is_empty());
        }
    }

    #[test]
    fn queries_report_the_stored_state() {
        let _guard = fresh();
        // SAFETY: the wrappers write only through pointers this test owns.
        unsafe {
            let mut out = [0_i32; 4];

            viewport(0, 1, 800, 600);
            get_integerv(VIEWPORT, out.as_mut_ptr());
            assert_eq!(out, [0, 1, 800, 600]);

            scissor(1, 2, 3, 4);
            get_integerv(SCISSOR_BOX, out.as_mut_ptr());
            assert_eq!(out, [1, 2, 3, 4]);

            get_integerv(MAX_VIEWPORT_DIMS, out.as_mut_ptr());
            assert_eq!(out[..2], [16384, 16384]);

            get_integerv(MAX_TEXTURE_SIZE, &mut out[0]);
            assert_eq!(out[0], 16384);
            get_integerv(MAJOR_VERSION, &mut out[0]);
            assert_eq!(out[0], 0, "no driver means no GL version");
            get_integerv(MINOR_VERSION, &mut out[0]);
            assert_eq!(out[0], 0);
            get_integerv(CONTEXT_PROFILE_MASK, &mut out[0]);
            assert_eq!(out[0], 0, "no driver means no core profile");
            get_integerv(0xdead_beef, &mut out[0]);
            assert_eq!(out[0], 0);

            pixel_storei(UNPACK_ALIGNMENT, 1);
            pixel_storei(PACK_ALIGNMENT, 8);
            pixel_storei(UNPACK_ROW_LENGTH, 12);
            get_integerv(UNPACK_ALIGNMENT, &mut out[0]);
            get_integerv(PACK_ALIGNMENT, &mut out[1]);
            get_integerv(UNPACK_ROW_LENGTH, &mut out[2]);
            get_integerv(PACK_ROW_LENGTH, &mut out[3]);
            assert_eq!(out, [1, 8, 12, 0]);

            read_buffer(0x0404);
            draw_buffer(0x0405);
            get_integerv(READ_BUFFER, &mut out[0]);
            get_integerv(DRAW_BUFFER, &mut out[1]);
            assert_eq!(out[..2], [0x0404, 0x0405]);

            // Null out is ignored.
            get_integerv(VIEWPORT, std::ptr::null_mut());
        }
    }

    #[test]
    fn bindings_and_objects_round_trip_through_queries() {
        let _guard = fresh();
        // SAFETY: the wrappers write only through pointers this test owns.
        unsafe {
            let mut out = [0_i32; 4];

            bind_buffer(ARRAY_BUFFER, 7);
            bind_buffer(ELEMENT_ARRAY_BUFFER, 9);
            let mut textures = [0_u32; 2];
            gen_textures(2, textures.as_mut_ptr());
            bind_texture(TEXTURE_2D, textures[0]);
            bind_texture(TEXTURE_RECTANGLE, textures[1]);
            bind_renderbuffer(RENDERBUFFER, 42);
            bind_vertex_array_software(5);
            bind_framebuffer(FRAMEBUFFER, 3);
            active_texture(0x84C1);

            get_integerv(ARRAY_BUFFER_BINDING, &mut out[0]);
            get_integerv(ELEMENT_ARRAY_BUFFER_BINDING, &mut out[1]);
            get_integerv(TEXTURE_BINDING_2D, &mut out[2]);
            get_integerv(TEXTURE_BINDING_RECTANGLE, &mut out[3]);
            // Active texture is now unit 1, which has no textures bound yet.
            assert_eq!(out, [7, 9, 0, 0]);
            active_texture(0x84C0);
            get_integerv(TEXTURE_BINDING_2D, &mut out[2]);
            get_integerv(TEXTURE_BINDING_RECTANGLE, &mut out[3]);
            assert_eq!(out, [7, 9, textures[0] as i32, textures[1] as i32]);
            active_texture(0x84C1);

            get_integerv(RENDERBUFFER_BINDING, &mut out[0]);
            get_integerv(VERTEX_ARRAY_BINDING, &mut out[1]);
            get_integerv(DRAW_FRAMEBUFFER_BINDING, &mut out[2]);
            get_integerv(READ_FRAMEBUFFER_BINDING, &mut out[3]);
            assert_eq!(out, [42, 5, 3, 3]);

            bind_framebuffer(READ_FRAMEBUFFER, 11);
            get_integerv(DRAW_FRAMEBUFFER_BINDING, &mut out[0]);
            get_integerv(READ_FRAMEBUFFER_BINDING, &mut out[1]);
            get_integerv(ACTIVE_TEXTURE, &mut out[2]);
            assert_eq!(out[..3], [3, 11, 0x84C1]);

            // Deleting clears stale bindings.
            delete_textures(1, textures.as_ptr());
            get_integerv(TEXTURE_BINDING_2D, &mut out[0]);
            assert_eq!(out[0], 0);
            delete_textures(1, textures.as_ptr().add(1));
            get_integerv(TEXTURE_BINDING_RECTANGLE, &mut out[0]);
            assert_eq!(out[0], 0);

            let buffer = 7_u32;
            delete_buffers(1, &buffer);
            get_integerv(ARRAY_BUFFER_BINDING, &mut out[0]);
            assert_eq!(out[0], 0);

            // Deleting the bound vertex array resets the binding.
            let vertex_array = 5_u32;
            delete_vertex_arrays_software(1, &vertex_array);
            get_integerv(VERTEX_ARRAY_BINDING, &mut out[0]);
            assert_eq!(out[0], 0);
        }
    }

    #[test]
    fn shaders_and_programs_report_no_link_in_software() {
        let _guard = fresh();
        // SAFETY: the wrappers write only through pointers this test owns.
        unsafe {
            let shader = create_shader(0x8B31); // GL_VERTEX_SHADER
            assert_ne!(shader, 0);
            let program = create_program();
            assert_ne!(program, 0);
            attach_shader(program, shader);
            compile_shader(shader);
            link_program(program);
            use_program(program);

            let mut answer = [0_i32; 1];
            get_shaderiv(shader, COMPILE_STATUS, answer.as_mut_ptr());
            assert_eq!(answer[0], 0);
            get_shaderiv(shader, SHADER_TYPE, answer.as_mut_ptr());
            assert_eq!(answer[0], 0x8B31);
            get_shaderiv(shader, INFO_LOG_LENGTH, answer.as_mut_ptr());
            assert_eq!(answer[0], 0);

            get_programiv(program, LINK_STATUS, answer.as_mut_ptr());
            assert_eq!(answer[0], 0);
            get_programiv(program, VALIDATE_STATUS, answer.as_mut_ptr());
            assert_eq!(answer[0], 0);
            get_programiv(program, ATTACHED_SHADERS, answer.as_mut_ptr());
            assert_eq!(answer[0], 1);
            get_programiv(program, ACTIVE_UNIFORMS, answer.as_mut_ptr());
            assert_eq!(answer[0], 0);
            get_programiv(program, ACTIVE_ATTRIBUTES, answer.as_mut_ptr());
            assert_eq!(answer[0], 0);

            get_integerv(CURRENT_PROGRAM, answer.as_mut_ptr());
            assert_eq!(answer[0], program as i32);

            let name = c"none";
            assert_eq!(get_attrib_location(program, name.as_ptr()), -1);
            assert_eq!(get_uniform_location(program, name.as_ptr()), -1);

            let mut length = 9_i32;
            let mut size = 9_i32;
            let mut kind = 9_u32;
            let mut text = [1 as c_char; 4];
            get_active_attrib(
                program,
                0,
                text.len() as i32,
                &mut length,
                &mut size,
                &mut kind,
                text.as_mut_ptr(),
            );
            assert_eq!((length, size, kind), (0, 0, 0));
            assert_eq!(text[0], 0);

            let mut text = [1 as c_char; 4];
            get_active_uniform(
                program,
                0,
                text.len() as i32,
                &mut length,
                &mut size,
                &mut kind,
                text.as_mut_ptr(),
            );
            assert_eq!((length, size, kind), (0, 0, 0));
            assert_eq!(text[0], 0);

            delete_shader(shader);
            delete_program(program);
            get_integerv(CURRENT_PROGRAM, answer.as_mut_ptr());
            assert_eq!(answer[0], 0);
            get_programiv(program, LINK_STATUS, answer.as_mut_ptr());
            assert_eq!(answer[0], 0);
        }
    }

    #[test]
    fn capability_and_error_state() {
        let _guard = fresh();
        // SAFETY: no pointers are passed here.
        unsafe {
            assert_eq!(get_error(), 0);
            assert_eq!(
                check_framebuffer_status(FRAMEBUFFER),
                FRAMEBUFFER_UNSUPPORTED
            );
            assert_eq!(is_enabled(0x0BE2), 0);
            enable(0x0BE2);
            assert_eq!(is_enabled(0x0BE2), 1);
            enable(0x0B71);
            assert_eq!(is_enabled(0x0B71), 1);
            disable(0x0BE2);
            assert_eq!(is_enabled(0x0BE2), 0);
            assert_eq!(is_enabled(0x0B71), 1);
        }
    }

    #[test]
    fn fences_are_signalable_live_objects() {
        let _guard = fresh();
        // SAFETY: the fence pointers are this module's own boxes or null.
        unsafe {
            let sync = fence_sync(0x9117, 0);
            assert!(!sync.is_null());
            assert_eq!(is_sync(sync), 1);
            assert_eq!(client_wait_sync(sync, 0, u64::MAX), ALREADY_SIGNALED);
            delete_sync(sync);
            assert_eq!(is_sync(sync), 0);
            assert_eq!(client_wait_sync(sync, 0, 0), WAIT_FAILED);
            // Deleting null or twice is harmless. (The freed address is no
            // longer live, so it is never dereferenced.)
            delete_sync(std::ptr::null_mut());
            // A null sync cannot be signalled.
            assert_eq!(client_wait_sync(std::ptr::null_mut(), 0, 0), WAIT_FAILED);
        }
    }

    #[test]
    fn read_pixels_clears_the_requested_layout() {
        let _guard = fresh();
        // SAFETY: the pixel buffers are this test's own arrays.
        unsafe {
            let mut pixels = [0xAA_u8; 32];
            read_pixels(
                0,
                0,
                2,
                2,
                0x1908,
                0x1401,
                pixels.as_mut_ptr().cast::<c_void>(),
            );
            assert_eq!(&pixels[..16], &[0_u8; 16]);
            assert_eq!(pixels[16], 0xAA);

            let mut more = [0xFF_u8; 32];
            read_pixels(
                0,
                0,
                1,
                2,
                0x1907,
                0x1406,
                more.as_mut_ptr().cast::<c_void>(),
            );
            assert_eq!(&more[..24], &[0_u8; 24]);
            assert_eq!(more[24], 0xFF);

            // Unknown layout and negative dimensions leave the buffer untouched.
            let mut untouched = [0x55_u8; 8];
            read_pixels(
                0,
                0,
                1,
                1,
                0x9999,
                0x1401,
                untouched.as_mut_ptr().cast::<c_void>(),
            );
            assert_eq!(untouched, [0x55; 8]);
            read_pixels(
                0,
                0,
                -1,
                1,
                0x1908,
                0x1401,
                untouched.as_mut_ptr().cast::<c_void>(),
            );
            assert_eq!(untouched, [0x55; 8]);
        }
    }

    #[test]
    fn read_pixels_honours_pack_layout_and_refuses_unsafe_state() {
        let _guard = fresh();
        // SAFETY: the pixel buffers are this test's own arrays.
        unsafe {
            // Four-byte alignment pads two valid bytes out to a four-byte
            // stride; one skipped row and one skipped pixel shift the start.
            pixel_storei(PACK_ALIGNMENT, 4);
            pixel_storei(PACK_ROW_LENGTH, 2);
            pixel_storei(PACK_SKIP_ROWS, 1);
            pixel_storei(PACK_SKIP_PIXELS, 1);
            let mut pixels = [0xAA_u8; 16];
            read_pixels(
                0,
                0,
                2,
                2,
                0x1903,
                0x1401,
                pixels.as_mut_ptr().cast::<c_void>(),
            );
            assert_eq!(&pixels[..5], &[0xAA; 5]);
            assert_eq!(&pixels[5..7], &[0; 2]);
            assert_eq!(&pixels[7..9], &[0xAA; 2]);
            assert_eq!(&pixels[9..11], &[0; 2]);
            assert_eq!(&pixels[11..], &[0xAA; 5]);

            // A row length shorter than the read makes rows overlap. Only
            // valid pixels are written, and the last row stays inside.
            pixel_storei(PACK_ALIGNMENT, 1);
            pixel_storei(PACK_ROW_LENGTH, 1);
            pixel_storei(PACK_SKIP_ROWS, 0);
            pixel_storei(PACK_SKIP_PIXELS, 0);
            let mut overlap = [0xAA_u8; 8];
            read_pixels(
                0,
                0,
                3,
                3,
                0x1903,
                0x1401,
                overlap.as_mut_ptr().cast::<c_void>(),
            );
            assert_eq!(&overlap[..5], &[0; 5]);
            assert_eq!(&overlap[5..], &[0xAA; 3]);

            // An alignment no GL accepts raises an error and writes nothing.
            pixel_storei(PACK_ALIGNMENT, 3);
            let mut untouched = [0x55_u8; 8];
            read_pixels(
                0,
                0,
                1,
                1,
                0x1908,
                0x1401,
                untouched.as_mut_ptr().cast::<c_void>(),
            );
            assert_eq!(untouched, [0x55; 8]);
            assert_eq!(get_error(), INVALID_VALUE);
            assert_eq!(get_error(), 0, "glGetError clears the error flag");

            // A bound pixel pack buffer makes `data` an offset, not a pointer.
            pixel_storei(PACK_ALIGNMENT, 4);
            pixel_storei(PACK_ROW_LENGTH, 0);
            bind_buffer(PIXEL_PACK_BUFFER, 7);
            let mut offset = [0xAA_u8; 8];
            read_pixels(
                0,
                0,
                1,
                1,
                0x1908,
                0x1401,
                offset.as_mut_ptr().cast::<c_void>(),
            );
            assert_eq!(offset, [0xAA; 8]);
            assert_eq!(get_error(), INVALID_OPERATION);
            bind_buffer(PIXEL_PACK_BUFFER, 0);
            read_pixels(
                0,
                0,
                1,
                1,
                0x1908,
                0x1401,
                offset.as_mut_ptr().cast::<c_void>(),
            );
            assert_eq!(&offset[..4], &[0; 4]);
        }
    }

    #[test]
    fn float_pixel_store_changes_the_readback_layout() {
        let _guard = fresh();
        let mut pixels = [0xAA_u8; 8];
        unsafe {
            pixel_storef(PACK_ALIGNMENT, 1.0);
            pixel_storef(PACK_ROW_LENGTH, 2.8);
            pixel_storef(PACK_SKIP_PIXELS, 0.75);
            read_pixels(0, 0, 1, 2, 0x1903, 0x1401, pixels.as_mut_ptr().cast());
            assert_eq!(get_error(), 0);
        }
        assert_eq!(pixels, [0xAA, 0, 0xAA, 0xAA, 0, 0xAA, 0xAA, 0xAA]);
    }

    #[test]
    fn partial_or_inconsistent_pack_driver_never_writes_client_memory() {
        let _guard = fresh();
        unsafe extern "C" fn defaults(name: u32, out: *mut i32) {
            unsafe { out.write(if name == PACK_ALIGNMENT { 4 } else { 0 }) };
        }
        unsafe extern "C" fn bound(name: u32, out: *mut i32) {
            if name == PIXEL_PACK_BUFFER_BINDING {
                unsafe { out.write(1) };
            } else {
                unsafe { defaults(name, out) };
            }
        }
        unsafe extern "C" fn unanswered(_: u32, _: *mut i32) {}
        unsafe extern "C" fn real(
            _: i32,
            _: i32,
            _: i32,
            _: i32,
            _: u32,
            _: u32,
            data: *mut c_void,
        ) {
            // Mark a forwarded call, even when the argument represents an offset.
            unsafe { data.cast::<u8>().write(0xBB) };
        }
        let complete = PackDriver {
            open: true,
            logical: true,
            native: true,
            bind: true,
            delete: true,
            store_i: true,
            store_f: true,
            get: Some(defaults),
            read: None,
        };
        let read = |driver: PackDriver, pixels: &mut [u8; 8]| unsafe {
            driver.read_pixels([0, 0, 1, 1], 0x1908, 0x1401, pixels.as_mut_ptr().cast());
            get_error()
        };
        let mut pixels = [0xAA; 8];
        for driver in [
            PackDriver {
                get: None,
                ..complete
            },
            PackDriver {
                bind: false,
                ..complete
            },
            PackDriver {
                store_f: false,
                ..complete
            },
            PackDriver {
                store_i: false,
                ..complete
            },
            PackDriver {
                native: false,
                ..complete
            },
            PackDriver {
                get: Some(bound),
                ..complete
            },
            PackDriver {
                get: Some(unanswered),
                ..complete
            },
        ] {
            for read_fn in [None, Some(real as ReadPixels)] {
                let driver = PackDriver {
                    read: read_fn,
                    ..driver
                };
                assert_eq!(read(driver, &mut pixels), INVALID_OPERATION);
                assert_eq!(pixels, [0xAA; 8]);
            }
        }
        let forwarding = PackDriver {
            read: Some(real),
            ..complete
        };
        mirror_pack_param(PACK_ALIGNMENT, 1);
        for driver in [complete, forwarding] {
            assert_eq!(read(driver, &mut pixels), INVALID_OPERATION);
            assert_eq!(pixels, [0xAA; 8]);
        }
        mirror_pack_param(PACK_ALIGNMENT, 4);
        mirror_buffer_binding(PIXEL_PACK_BUFFER, 7);
        assert_eq!(read(forwarding, &mut pixels), INVALID_OPERATION);
        let with_pbo = PackDriver {
            get: Some(bound),
            ..forwarding
        };
        assert_eq!(read(with_pbo, &mut pixels), INVALID_OPERATION);
        assert_eq!(pixels, [0xAA; 8]);
        mirror_buffer_binding(PIXEL_PACK_BUFFER, 1);
        assert_eq!(read(with_pbo, &mut pixels), 0);
        assert_eq!(pixels[0], 0xBB);
        mirror_buffer_binding(PIXEL_PACK_BUFFER, 0);
        assert_eq!(read(complete, &mut pixels), 0);
        assert_eq!(&pixels[..4], &[0; 4]);
        assert_eq!(read(forwarding, &mut pixels), 0);
        assert_eq!(pixels[0], 0xBB);
    }

    #[test]
    fn driver_state_sync_drives_driverless_readback() {
        let _guard = fresh();
        // SAFETY: the pixel buffer is this test's own array.
        unsafe {
            // The same mirroring used after a driver call must be honoured by
            // a fallback readback in that context.
            mirror_pack_param(PACK_ALIGNMENT, 1);
            mirror_pack_param(PACK_ROW_LENGTH, 2);
            let mut pixels = [0xAA_u8; 4];
            read_pixels(
                0,
                0,
                1,
                1,
                0x1903,
                0x1401,
                pixels.as_mut_ptr().cast::<c_void>(),
            );
            assert_eq!(pixels, [0, 0xAA, 0xAA, 0xAA]);
            assert_eq!(get_error(), 0);

            mirror_pack_param(PACK_ALIGNMENT, 3);
            let mut untouched = [0x55_u8; 4];
            read_pixels(
                0,
                0,
                1,
                1,
                0x1908,
                0x1401,
                untouched.as_mut_ptr().cast::<c_void>(),
            );
            assert_eq!(untouched, [0x55; 4]);
            assert_eq!(get_error(), INVALID_VALUE);

            mirror_buffer_binding(PIXEL_PACK_BUFFER, 9);
            read_pixels(
                0,
                0,
                1,
                1,
                0x1908,
                0x1401,
                untouched.as_mut_ptr().cast::<c_void>(),
            );
            assert_eq!(untouched, [0x55; 4]);
            assert_eq!(get_error(), INVALID_OPERATION);
        }
    }

    #[test]
    fn destroy_context_state_clears_the_mirror_for_that_address() {
        let _guard = fresh();
        // SAFETY: no arguments; the mirror uses the current context key.
        let ctx = unsafe { appkit::opengl::CGLGetCurrentContext() };
        *state() = State::new();
        // SAFETY: no pointers are read or written by these state updates.
        unsafe {
            pixel_storei(PACK_ALIGNMENT, 1);
            bind_buffer(PIXEL_PACK_BUFFER, 7);
        }
        let before = state().pixel_store.get(&PACK_ALIGNMENT).copied();
        assert_eq!(before, Some(1));
        assert_eq!(state().bound_buffers.get(&PIXEL_PACK_BUFFER), Some(&7));

        crate::destroy_context_state(ctx);
        assert_eq!(state().pixel_store.get(&PACK_ALIGNMENT), None);
        assert_eq!(state().bound_buffers.get(&PIXEL_PACK_BUFFER), None);
    }

    #[test]
    fn texture_bindings_are_per_unit_and_target() {
        let _guard = fresh();
        // SAFETY: the wrappers write only through pointers this test owns.
        unsafe {
            let mut names = [0_u32; 2];
            gen_textures(2, names.as_mut_ptr());
            let mut out = [0_i32; 1];

            bind_texture(TEXTURE_2D, names[0]);
            active_texture(TEXTURE0 + 1);
            get_integerv(TEXTURE_BINDING_2D, out.as_mut_ptr());
            assert_eq!(out[0], 0, "unit 1 has no binding yet");
            bind_texture(TEXTURE_2D, names[1]);
            get_integerv(TEXTURE_BINDING_2D, out.as_mut_ptr());
            assert_eq!(out[0], names[1] as i32);

            active_texture(TEXTURE0);
            get_integerv(TEXTURE_BINDING_2D, out.as_mut_ptr());
            assert_eq!(out[0], names[0] as i32);
            // Deleting on one unit must clear that unit's binding only.
            delete_textures(1, names.as_ptr().add(1));
            active_texture(TEXTURE0 + 1);
            get_integerv(TEXTURE_BINDING_2D, out.as_mut_ptr());
            assert_eq!(out[0], 0);
            active_texture(TEXTURE0);
            get_integerv(TEXTURE_BINDING_2D, out.as_mut_ptr());
            assert_eq!(out[0], names[0] as i32);
        }
    }

    #[test]
    fn software_vertex_arrays_round_trip() {
        let _guard = fresh();
        // SAFETY: the wrappers write only through pointers this test owns.
        unsafe {
            let mut names = [0_u32; 2];
            gen_vertex_arrays_software(2, names.as_mut_ptr());
            assert!(names.iter().all(|&name| name != 0));
            assert!(state().vertex_arrays.contains(&names[0]));
            delete_vertex_arrays_software(1, names.as_ptr());
            assert!(!state().vertex_arrays.contains(&names[0]));
        }
    }

    #[test]
    fn no_op_entries_accept_calls_without_a_driver() {
        let _guard = fresh();
        // SAFETY: pointer arguments are null and the driverless path never
        // dereferences them.
        unsafe {
            let null_void = std::ptr::null::<c_void>();
            let null_f32 = std::ptr::null::<f32>();
            let null_i32 = std::ptr::null_mut::<i32>();
            let null_u32 = std::ptr::null_mut::<u32>();
            let null_char = std::ptr::null_mut::<c_char>();
            blend_color(0.0, 0.0, 0.0, 1.0);
            blend_equation(0x8006);
            blend_func(1, 0);
            blit_framebuffer(0, 0, 1, 1, 0, 0, 1, 1, 0x4000, 0x2600);
            buffer_data(ARRAY_BUFFER, 16, null_void, 0x88E4);
            buffer_sub_data(ARRAY_BUFFER, 0, 16, null_void);
            clear(0x4000);
            clear_color(0.0, 0.0, 0.0, 0.0);
            clear_depth(1.0);
            clear_stencil(0);
            cull_face(0x0405);
            depth_func(0x0203);
            depth_mask(1);
            depth_range(0.0, 1.0);
            disable_vertex_attrib_array(0);
            draw_arrays(0x0004, 0, 0);
            enable_vertex_attrib_array(0);
            framebuffer_renderbuffer(FRAMEBUFFER, 0x8CE0, RENDERBUFFER, 0);
            framebuffer_texture_2d(FRAMEBUFFER, 0x8CE0, TEXTURE_2D, 0, 0);
            front_face(0x0901);
            renderbuffer_storage(RENDERBUFFER, 0x8058, 1, 1);
            renderbuffer_storage_multisample(RENDERBUFFER, 4, 0x8058, 1, 1);
            stencil_func(0x0207, 0, 0xFF);
            stencil_mask(0xFF);
            stencil_op(0x1E00, 0x1E00, 0x1E00);
            tex_parameteri(TEXTURE_2D, 0x2801, 0x2601);
            texture_range_apple(TEXTURE_2D, 0, null_void);
            uniform_1fv(0, 0, null_f32);
            uniform_1i(0, 0);
            uniform_2fv(0, 0, null_f32);
            uniform_3fv(0, 0, null_f32);
            uniform_4fv(0, 0, null_f32);
            uniform_matrix_4fv(0, 0, 0, null_f32);
            vertex_attrib_pointer(0, 4, 0x1406, 0, 0, null_void);
            // A null parameter pointer is ignored by the query entry points.
            get_programiv(0, LINK_STATUS, null_i32);
            get_shaderiv(0, COMPILE_STATUS, null_i32);
            get_active_attrib(0, 0, 0, null_i32, null_i32, null_u32, null_char);
            get_active_uniform(0, 0, 0, null_i32, null_i32, null_u32, null_char);
        }
    }

    #[test]
    fn address_covers_every_driverless_entry() {
        for name in [
            "glActiveTexture",
            "glAttachShader",
            "glBindBuffer",
            "glBindRenderbuffer",
            "glBlendColor",
            "glBlendEquation",
            "glBlendFunc",
            "glBlitFramebuffer",
            "glBufferData",
            "glBufferSubData",
            "glCheckFramebufferStatus",
            "glClear",
            "glClearColor",
            "glClearDepth",
            "glClearStencil",
            "glClientWaitSync",
            "glCompileShader",
            "glCreateProgram",
            "glCreateShader",
            "glCullFace",
            "glDeleteBuffers",
            "glDeleteFramebuffers",
            "glDeleteProgram",
            "glDeleteRenderbuffers",
            "glDeleteShader",
            "glDeleteSync",
            "glDepthFunc",
            "glDepthMask",
            "glDepthRange",
            "glDisable",
            "glDisableVertexAttribArray",
            "glDrawArrays",
            "glDrawBuffer",
            "glEnable",
            "glEnableVertexAttribArray",
            "glFenceSync",
            "glFramebufferRenderbuffer",
            "glFramebufferTexture2D",
            "glFrontFace",
            "glGenBuffers",
            "glGenFramebuffers",
            "glGenRenderbuffers",
            "glGenTextures",
            "glGetActiveAttrib",
            "glGetActiveUniform",
            "glGetAttribLocation",
            "glGetError",
            "glGetProgramiv",
            "glGetShaderiv",
            "glGetUniformLocation",
            "glIsEnabled",
            "glIsSync",
            "glLinkProgram",
            "glPixelStoref",
            "glPixelStorei",
            "glReadBuffer",
            "glReadPixels",
            "glRenderbufferStorage",
            "glRenderbufferStorageMultisample",
            "glScissor",
            "glStencilFunc",
            "glStencilMask",
            "glStencilOp",
            "glTexParameteri",
            "glTextureRangeAPPLE",
            "glUniform1fv",
            "glUniform1i",
            "glUniform2fv",
            "glUniform3fv",
            "glUniform4fv",
            "glUniformMatrix4fv",
            "glUseProgram",
            "glVertexAttribPointer",
            "glViewport",
        ] {
            assert!(address(name).is_some(), "{name}");
            assert!(crate::names::library(name).is_some(), "{name}");
        }
        assert!(address("glDispatchCompute").is_none());
    }
}
