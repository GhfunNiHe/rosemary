use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use coreaudio::ComponentDescription;

/// `OSStatus` values from `<AudioToolbox/AUGraph.h>`, and `noErr`.
pub const SUCCESS: i32 = 0;
const PARAM_ERR: i32 = -50;
const NODE_NOT_FOUND: i32 = -10860;
const INVALID_CONNECTION: i32 = -10861;
const CANNOT_DO_IN_CURRENT_CONTEXT: i32 = -10863;
const INVALID_AUDIO_UNIT: i32 = -10864;

/// `AUNode`, which is a `SInt32` a graph hands out and the caller passes back.
type Node = i32;

struct NodeEntry {
    node: Node,
    description: ComponentDescription,
    /// The `AudioUnit` behind it, or null where this runtime has no such
    /// component. See [`AUGraphOpen`].
    unit: *mut c_void,
}

/// One connection: an output bus of one node feeding an input bus of another.
struct Connection {
    source: Node,
    source_bus: u32,
    destination: Node,
    destination_bus: u32,
}

#[derive(Default)]
struct Graph {
    id: u64,
    nodes: Vec<NodeEntry>,
    connections: Vec<Connection>,
    callback_inputs: Vec<(Node, u32)>,
    /// The number the next `AUGraphAddNode` hands out. One-based, because zero
    /// is the value a caller's uninitialised `AUNode` holds.
    next_node: Node,
    open: bool,
    initialized: bool,
    running: bool,
    /// Set while a change is in flight, between the lock being dropped for the
    /// `coreaudio` calls it makes and the commit that follows them.
    mutating: bool,
    /// Counts the changes that were let in, so a commit can tell whether the
    /// graph it snapshotted is still the one underneath it.
    generation: u64,
}

// SAFETY: `unit` is a handle `coreaudio` made and is only ever passed back to
// it; everything else is plain data. All of it is behind the registry's mutex.
unsafe impl Send for Graph {}

/// Every graph handed out, by the handle the caller holds - the address of its
/// own box, which is stable for as long as the graph lives.
static GRAPHS: Mutex<Vec<(usize, Box<Graph>)>> = Mutex::new(Vec::new());
static NEXT_GRAPH_ID: AtomicU64 = AtomicU64::new(1);

/// Run `f` over the graph `handle` names.
///
/// `f` runs under the registry lock and must not call into `coreaudio`. A
/// render thread holds a unit's lock while the guest's callback queries the
/// graph, so a thread that held this lock and then waited for that unit would
/// deadlock. Callers snapshot under the lock, call `coreaudio` without it, and
/// take the lock again to commit.
fn with_graph<T>(handle: *mut c_void, f: impl FnOnce(&mut Graph) -> T) -> Option<T> {
    let mut graphs = GRAPHS.lock().unwrap_or_else(|e| e.into_inner());
    let graph = graphs.iter_mut().find(|(h, _)| *h == handle as usize)?;
    Some(f(&mut graph.1))
}

/// A change's claim on a graph, held across the `coreaudio` calls it makes
/// without the registry lock.
///
/// Concurrent changes are refused rather than interleaved: two of them would
/// each hold a snapshot of a graph the other has already altered, and commit it
/// over the other's work. Read-only queries never take a claim, so a render
/// callback may still ask what the graph is doing while a change is in flight.
struct Mutation {
    handle: usize,
    graph_id: u64,
    generation: u64,
}

impl Mutation {
    /// Claim `handle`, or the status that says why not.
    fn begin(handle: *mut c_void) -> Result<Self, i32> {
        let mut graphs = GRAPHS.lock().unwrap_or_else(|e| e.into_inner());
        let Some((_, graph)) = graphs.iter_mut().find(|(h, _)| *h == handle as usize) else {
            return Err(INVALID_AUDIO_UNIT);
        };
        if graph.mutating {
            return Err(CANNOT_DO_IN_CURRENT_CONTEXT);
        }
        graph.mutating = true;
        graph.generation += 1;
        Ok(Self {
            handle: handle as usize,
            graph_id: graph.id,
            generation: graph.generation,
        })
    }
}

impl Drop for Mutation {
    fn drop(&mut self) {
        let mut graphs = GRAPHS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, graph)) = graphs.iter_mut().find(|(h, _)| *h == self.handle) {
            if graph.id == self.graph_id && graph.generation == self.generation {
                graph.mutating = false;
            }
        }
    }
}

/// Run `f` over the graph this claim was taken on, if it is still that graph.
///
/// `f` runs under the registry lock and must not call into `coreaudio`.
fn with_mutation<T>(mutation: &Mutation, f: impl FnOnce(&mut Graph) -> T) -> Option<T> {
    let mut graphs = GRAPHS.lock().unwrap_or_else(|e| e.into_inner());
    let (_, graph) = graphs.iter_mut().find(|(h, _)| *h == mutation.handle)?;
    if graph.id != mutation.graph_id || graph.generation != mutation.generation {
        return None;
    }
    Some(f(graph))
}

impl Graph {
    fn node(&self, node: Node) -> Option<&NodeEntry> {
        self.nodes.iter().find(|entry| entry.node == node)
    }

    /// The nodes that have no unit yet, for [`instantiate_pending`].
    fn unbuilt_nodes(&self) -> Vec<(Node, ComponentDescription)> {
        self.nodes
            .iter()
            .filter(|entry| entry.unit.is_null())
            .map(|entry| (entry.node, entry.description))
            .collect()
    }

    /// Every unit the graph has, for calls made after the lock is released.
    fn units(&self) -> Vec<*mut c_void> {
        self.nodes
            .iter()
            .map(|entry| entry.unit)
            .filter(|unit| !unit.is_null())
            .collect()
    }
}

/// Make the units for `pending`, answering the description of the first one it
/// could not build, which is what the caller is told about.
///
/// No graph lock may be held: making a unit takes `coreaudio`'s locks.
fn build_units(
    pending: Vec<(Node, ComponentDescription)>,
) -> (Vec<(Node, *mut c_void)>, Option<ComponentDescription>) {
    let mut built = Vec::new();
    let mut unbuilt = None;
    for (node, description) in pending {
        // SAFETY: a readable description.
        let component =
            unsafe { coreaudio::AudioComponentFindNext(std::ptr::null_mut(), &description) };
        if component.is_null() {
            unbuilt.get_or_insert(description);
            continue;
        }
        let mut unit = std::ptr::null_mut();
        // SAFETY: a component that was just found, and a writable handle.
        let status = unsafe { coreaudio::AudioComponentInstanceNew(component, &mut unit) };
        match status == SUCCESS && !unit.is_null() {
            true => built.push((node, unit)),
            false => {
                unbuilt.get_or_insert(description);
            }
        }
    }
    (built, unbuilt)
}

/// Give each built unit to its node. A unit whose node was removed, closed or
/// already built by a concurrent open is disposed of instead.
fn commit_units(mutation: &Mutation, built: &[(Node, *mut c_void)]) {
    let rejected = with_mutation(mutation, |graph| {
        let mut rejected = Vec::new();
        for &(node, unit) in built {
            match graph.nodes.iter_mut().find(|entry| entry.node == node) {
                Some(entry) if entry.unit.is_null() => entry.unit = unit,
                _ => rejected.push(unit),
            }
        }
        rejected
    })
    .unwrap_or_else(|| built.iter().map(|&(_, unit)| unit).collect());
    for unit in rejected {
        // SAFETY: a unit this module made through `coreaudio`.
        unsafe { coreaudio::AudioComponentInstanceDispose(unit) };
    }
}

/// Build and commit the units of `pending`, naming a component this runtime
/// has not got.
fn instantiate_pending(mutation: &Mutation, pending: Vec<(Node, ComponentDescription)>) {
    if pending.is_empty() {
        return;
    }
    let (built, unbuilt) = build_units(pending);
    commit_units(mutation, &built);
    if let Some(description) = unbuilt {
        report_unbuilt(&description);
    }
}

/// Say which component a graph asked for and this runtime has not got.
///
/// Once per description: a graph is opened and re-opened, and a program that
/// adds a voice per sound would otherwise print this per sound.
fn report_unbuilt(description: &ComponentDescription) {
    static SAID: Mutex<Vec<ComponentDescription>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(description) {
        return;
    }
    said.push(*description);
    eprintln!(
        "rosemary: audio: this program's audio graph wants an audio unit of type {} subtype {} \
         ({}), which this runtime does not implement - the graph runs without it",
        coreaudio::trace_code(description.kind),
        coreaudio::trace_code(description.subtype),
        coreaudio::trace_code(description.manufacturer),
    );
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn NewAUGraph(out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return PARAM_ERR;
    }
    let mut graph = Box::new(Graph {
        id: NEXT_GRAPH_ID.fetch_add(1, Ordering::Relaxed),
        next_node: 1,
        ..Graph::default()
    });
    let handle = graph.as_mut() as *mut Graph as *mut c_void;
    GRAPHS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((handle as usize, graph));
    // SAFETY: a writable handle, as just checked.
    unsafe { *out = handle };
    coreaudio::trace(format_args!("NewAUGraph -> {handle:p}"), SUCCESS);
    SUCCESS
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn DisposeAUGraph(handle: *mut c_void) -> i32 {
    let mut graphs = GRAPHS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(index) = graphs.iter().position(|(h, _)| *h == handle as usize) else {
        return INVALID_AUDIO_UNIT;
    };
    if graphs[index].1.mutating {
        return CANNOT_DO_IN_CURRENT_CONTEXT;
    }
    let (_, graph) = graphs.remove(index);
    drop(graphs);
    for entry in &graph.nodes {
        if !entry.unit.is_null() {
            // SAFETY: a unit this module made through `coreaudio`.
            unsafe { coreaudio::AudioComponentInstanceDispose(entry.unit) };
        }
    }
    coreaudio::trace(format_args!("DisposeAUGraph({handle:p})"), SUCCESS);
    SUCCESS
}

/// `OSStatus AUGraphAddNode(AUGraph, const AudioComponentDescription *, AUNode *)`
///
/// The unit is not made here: `AUGraphOpen` is what opens the components, and a
/// node added to an already-open graph is opened on the spot to match.
#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphAddNode(
    handle: *mut c_void,
    description: *const ComponentDescription,
    out: *mut Node,
) -> i32 {
    if description.is_null() || out.is_null() {
        return PARAM_ERR;
    }
    // SAFETY: a readable description, as just checked.
    let description = unsafe { *description };
    let mutation = match Mutation::begin(handle) {
        Ok(mutation) => mutation,
        Err(status) => return status,
    };
    let Some((node, pending)) = with_mutation(&mutation, |graph| {
        let node = graph.next_node;
        graph.next_node += 1;
        graph.nodes.push(NodeEntry {
            node,
            description,
            unit: std::ptr::null_mut(),
        });
        let pending = match graph.open {
            true => graph.unbuilt_nodes(),
            false => Vec::new(),
        };
        (node, pending)
    }) else {
        return INVALID_AUDIO_UNIT;
    };
    instantiate_pending(&mutation, pending);
    // SAFETY: a writable node, as just checked.
    unsafe { *out = node };
    coreaudio::trace(
        format_args!(
            "AUGraphAddNode({handle:p}, type {} subtype {}) -> node {node}",
            coreaudio::trace_code(description.kind),
            coreaudio::trace_code(description.subtype),
        ),
        SUCCESS,
    );
    SUCCESS
}

/// `OSStatus AUGraphOpen(AUGraph)` - instantiate every node's component.
///
/// A node whose component this runtime has not got is left with a null unit and
/// named once on the error stream. The graph still opens: the rest of it works,
/// and a program told its whole graph failed turns its audio off entirely,
/// which is a worse outcome than one missing unit.
#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphOpen(handle: *mut c_void) -> i32 {
    let mutation = match Mutation::begin(handle) {
        Ok(mutation) => mutation,
        Err(status) => return status,
    };
    let Some(pending) = with_mutation(&mutation, |graph| graph.unbuilt_nodes()) else {
        return INVALID_AUDIO_UNIT;
    };
    instantiate_pending(&mutation, pending);
    if with_mutation(&mutation, |graph| graph.open = true).is_none() {
        return INVALID_AUDIO_UNIT;
    }
    coreaudio::trace(format_args!("AUGraphOpen({handle:p})"), SUCCESS);
    SUCCESS
}

/// Close the audio units, keeping the node identifiers for a later open.
pub unsafe extern "C" fn AUGraphClose(handle: *mut c_void) -> i32 {
    let mutation = match Mutation::begin(handle) {
        Ok(mutation) => mutation,
        Err(status) => return status,
    };
    let units = with_mutation(&mutation, |graph| {
        if graph.running {
            return Err(CANNOT_DO_IN_CURRENT_CONTEXT);
        }
        graph.open = false;
        graph.initialized = false;
        graph.connections.clear();
        graph.callback_inputs.clear();
        Ok(graph
            .nodes
            .iter_mut()
            .map(|entry| std::mem::take(&mut entry.unit))
            .collect::<Vec<_>>())
    });
    let units = match units {
        None => return INVALID_AUDIO_UNIT,
        Some(Err(status)) => return status,
        Some(Ok(units)) => units,
    };
    // Disposal can wait for a callback which itself queries the graph.
    for unit in units {
        if !unit.is_null() {
            unsafe { coreaudio::AudioComponentInstanceDispose(unit) };
        }
    }
    SUCCESS
}

pub unsafe extern "C" fn AUGraphRemoveNode(handle: *mut c_void, node: Node) -> i32 {
    let mutation = match Mutation::begin(handle) {
        Ok(mutation) => mutation,
        Err(status) => return status,
    };
    let removed = with_mutation(&mutation, |graph| {
        let index = graph.nodes.iter().position(|entry| entry.node == node)?;
        // The inputs this node fed, released once the lock is.
        let fed: Vec<(*mut c_void, u32)> = graph
            .connections
            .iter()
            .filter(|edge| edge.source == node)
            .filter_map(|edge| {
                let to = graph.node(edge.destination)?;
                Some((to.unit, edge.destination_bus))
            })
            .collect();
        graph
            .connections
            .retain(|edge| edge.source != node && edge.destination != node);
        graph.callback_inputs.retain(|&(n, _)| n != node);
        Some((graph.nodes.remove(index).unit, fed))
    });
    let (unit, fed) = match removed {
        None => return INVALID_AUDIO_UNIT,
        Some(None) => return NODE_NOT_FOUND,
        Some(Some(removed)) => removed,
    };
    for (to, bus) in fed {
        if !to.is_null() {
            coreaudio::disconnect(to, bus);
        }
    }
    match unit.is_null() {
        true => SUCCESS,
        // SAFETY: a unit this module made through `coreaudio`.
        false => unsafe { coreaudio::AudioComponentInstanceDispose(unit) },
    }
}

// The render path in CoreAudio owns the callback and enters the guest context.
fn set_callback(unit: *mut c_void, bus: u32, callback: [*mut c_void; 2]) -> i32 {
    const SET_RENDER_CALLBACK: u32 = 23;
    const INPUT_SCOPE: u32 = 1;
    unsafe {
        coreaudio::property::AudioUnitSetProperty(
            unit,
            SET_RENDER_CALLBACK,
            INPUT_SCOPE,
            bus,
            callback.as_ptr().cast(),
            std::mem::size_of_val(&callback) as u32,
        )
    }
}

/// `callback` holds a host-callable render proc and its unmodified cookie.
pub unsafe extern "C" fn AUGraphSetNodeInputCallback(
    handle: *mut c_void,
    node: Node,
    bus: u32,
    callback: *const c_void,
) -> i32 {
    if callback.is_null() {
        return PARAM_ERR;
    }
    // SAFETY: a readable render proc and cookie, as the caller promises.
    let callback = unsafe { callback.cast::<[*mut c_void; 2]>().read_unaligned() };
    let mutation = match Mutation::begin(handle) {
        Ok(mutation) => mutation,
        Err(status) => return status,
    };
    let unit = match with_mutation(&mutation, |graph| graph.node(node).map(|entry| entry.unit)) {
        None => return INVALID_AUDIO_UNIT,
        Some(None) => return NODE_NOT_FOUND,
        Some(Some(unit)) if unit.is_null() => return INVALID_AUDIO_UNIT,
        Some(Some(unit)) => unit,
    };
    let status = set_callback(unit, bus, callback);
    if status != SUCCESS {
        return status;
    }
    let installing = !callback[0].is_null();
    if installing {
        coreaudio::disconnect(unit, bus);
    }
    // A node closed or removed meanwhile took its records with it.
    with_mutation(&mutation, |graph| {
        if graph.node(node).map(|entry| entry.unit) != Some(unit) {
            return;
        }
        graph.callback_inputs.retain(|&input| input != (node, bus));
        if installing {
            graph.callback_inputs.push((node, bus));
            graph
                .connections
                .retain(|edge| (edge.destination, edge.destination_bus) != (node, bus));
        }
    });
    SUCCESS
}

/// `OSStatus AUGraphNodeInfo(AUGraph, AUNode, AudioComponentDescription *,
/// AudioUnit *)` - either output may be null, and a caller usually wants only
/// the unit.
#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphNodeInfo(
    handle: *mut c_void,
    node: Node,
    description: *mut ComponentDescription,
    unit: *mut *mut c_void,
) -> i32 {
    let Some(found) = with_graph(handle, |graph| {
        graph
            .node(node)
            .map(|entry| (entry.description, entry.unit))
    }) else {
        return INVALID_AUDIO_UNIT;
    };
    let Some((found_description, found_unit)) = found else {
        return NODE_NOT_FOUND;
    };
    if !description.is_null() {
        // SAFETY: a writable description, as just checked.
        unsafe { *description = found_description };
    }
    if !unit.is_null() {
        // SAFETY: a writable handle, as just checked.
        unsafe { *unit = found_unit };
    }
    SUCCESS
}

/// `OSStatus AUGraphConnectNodeInput(AUGraph, AUNode, UInt32, AUNode, UInt32)`
///
/// The connection is what makes the graph play: the device pulls the output
/// unit, which pulls whatever is connected to its input, and so on back through
/// the mixer to each voice. A connection replaces whatever fed that destination
/// bus, as CoreAudio's does.
#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphConnectNodeInput(
    handle: *mut c_void,
    source: Node,
    source_bus: u32,
    destination: Node,
    destination_bus: u32,
) -> i32 {
    let mutation = match Mutation::begin(handle) {
        Ok(mutation) => mutation,
        Err(status) => return status,
    };
    let snapshot = with_mutation(&mutation, |graph| {
        let (Some(from), Some(to)) = (
            graph.node(source).map(|entry| entry.unit),
            graph.node(destination).map(|entry| entry.unit),
        ) else {
            return Err(NODE_NOT_FOUND);
        };
        // A node whose component this runtime could not build has no unit, and
        // a connection to or from it is one that cannot carry audio.
        if from.is_null() || to.is_null() {
            return Err(INVALID_CONNECTION);
        }
        let had_callback = graph
            .callback_inputs
            .contains(&(destination, destination_bus));
        // One output bus feeds one input bus; disconnect any prior fan-out once
        // the graph lock is released. Reconnecting the same source to another
        // bus of the same node leaves the old bus behind unless it is named
        // here too.
        let stale: Vec<(*mut c_void, u32)> = graph
            .connections
            .iter()
            .filter(|c| {
                c.source == source
                    && c.source_bus == source_bus
                    && (c.destination, c.destination_bus) != (destination, destination_bus)
            })
            .filter_map(|c| {
                let unit = graph.node(c.destination)?.unit;
                (!unit.is_null()).then_some((unit, c.destination_bus))
            })
            .collect();
        Ok((from, to, had_callback, stale))
    });
    let (from, to, had_callback, stale) = match snapshot {
        None => return INVALID_AUDIO_UNIT,
        Some(Err(status)) => {
            coreaudio::trace(
                format_args!(
                    "AUGraphConnectNodeInput({handle:p}, {source}:{source_bus} -> \
                     {destination}:{destination_bus})"
                ),
                status,
            );
            return status;
        }
        Some(Ok(snapshot)) => snapshot,
    };

    let status = if !coreaudio::connect(from, to, destination_bus) {
        INVALID_CONNECTION
    } else if had_callback {
        let cleared = set_callback(to, destination_bus, [std::ptr::null_mut(); 2]);
        if cleared != SUCCESS {
            coreaudio::disconnect(to, destination_bus);
        }
        cleared
    } else {
        SUCCESS
    };

    if status != SUCCESS {
        coreaudio::trace(
            format_args!(
                "AUGraphConnectNodeInput({handle:p}, {source}:{source_bus} -> \
                 {destination}:{destination_bus})"
            ),
            status,
        );
        return status;
    }

    for (unit, bus) in stale {
        coreaudio::disconnect(unit, bus);
    }

    let committed = with_mutation(&mutation, |graph| {
        let same_from = graph.node(source).map(|entry| entry.unit) == Some(from);
        let same_to = graph.node(destination).map(|entry| entry.unit) == Some(to);
        if !same_from || !same_to {
            return false;
        }
        graph
            .callback_inputs
            .retain(|&input| input != (destination, destination_bus));
        graph.connections.retain(|c| {
            !(c.destination == destination && c.destination_bus == destination_bus)
                && !(c.source == source && c.source_bus == source_bus)
        });
        graph.connections.push(Connection {
            source,
            source_bus,
            destination,
            destination_bus,
        });
        true
    })
    .unwrap_or(false);

    let status = if committed {
        SUCCESS
    } else {
        coreaudio::disconnect(to, destination_bus);
        INVALID_CONNECTION
    };
    coreaudio::trace(
        format_args!(
            "AUGraphConnectNodeInput({handle:p}, {source}:{source_bus} -> \
             {destination}:{destination_bus})"
        ),
        status,
    );
    status
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphDisconnectNodeInput(
    handle: *mut c_void,
    destination: Node,
    destination_bus: u32,
) -> i32 {
    enum Target {
        Callback(*mut c_void),
        Connection(*mut c_void),
    }

    let mutation = match Mutation::begin(handle) {
        Ok(mutation) => mutation,
        Err(status) => return status,
    };
    let target = with_mutation(&mutation, |graph| {
        if graph
            .callback_inputs
            .contains(&(destination, destination_bus))
        {
            let Some(to) = graph.node(destination) else {
                return Err(NODE_NOT_FOUND);
            };
            return Ok(Target::Callback(to.unit));
        }
        let connected = graph
            .connections
            .iter()
            .any(|c| c.destination == destination && c.destination_bus == destination_bus);
        if !connected {
            return Err(INVALID_CONNECTION);
        }
        let unit = graph
            .node(destination)
            .map_or(std::ptr::null_mut(), |entry| entry.unit);
        Ok(Target::Connection(unit))
    });
    let target = match target {
        None => return INVALID_AUDIO_UNIT,
        Some(Err(status)) => return status,
        Some(Ok(target)) => target,
    };

    match target {
        Target::Callback(unit) => {
            if unit.is_null() {
                return INVALID_AUDIO_UNIT;
            }
            let status = set_callback(unit, destination_bus, [std::ptr::null_mut(); 2]);
            if status == SUCCESS {
                with_mutation(&mutation, |graph| {
                    if graph.node(destination).map(|entry| entry.unit) == Some(unit) {
                        graph
                            .callback_inputs
                            .retain(|&input| input != (destination, destination_bus));
                    }
                });
            }
            status
        }
        Target::Connection(unit) => {
            if !unit.is_null() {
                coreaudio::disconnect(unit, destination_bus);
            }
            with_mutation(&mutation, |graph| {
                graph.connections.retain(|c| {
                    !(c.destination == destination && c.destination_bus == destination_bus)
                });
            });
            SUCCESS
        }
    }
}

/// `OSStatus AUGraphInitialize(AUGraph)` - initialize each unit in turn.
#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphInitialize(handle: *mut c_void) -> i32 {
    let mutation = match Mutation::begin(handle) {
        Ok(mutation) => mutation,
        Err(status) => return status,
    };
    let units = with_mutation(&mutation, |graph| {
        if !graph.open {
            return Err(CANNOT_DO_IN_CURRENT_CONTEXT);
        }
        Ok(graph.units())
    });
    let units = match units {
        None => return INVALID_AUDIO_UNIT,
        Some(Err(status)) => {
            coreaudio::trace(format_args!("AUGraphInitialize({handle:p})"), status);
            return status;
        }
        Some(Ok(units)) => units,
    };
    let mut status = SUCCESS;
    for unit in units {
        // SAFETY: a unit this module made through `coreaudio`.
        let one = unsafe { coreaudio::AudioUnitInitialize(unit) };
        if one != SUCCESS && status == SUCCESS {
            status = one;
        }
    }
    let committed = with_mutation(&mutation, |graph| {
        if status == SUCCESS && graph.open {
            graph.initialized = true;
            SUCCESS
        } else if status == SUCCESS {
            CANNOT_DO_IN_CURRENT_CONTEXT
        } else {
            graph.initialized = false;
            status
        }
    })
    .unwrap_or(INVALID_AUDIO_UNIT);
    coreaudio::trace(format_args!("AUGraphInitialize({handle:p})"), committed);
    committed
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphUninitialize(handle: *mut c_void) -> i32 {
    let mutation = match Mutation::begin(handle) {
        Ok(mutation) => mutation,
        Err(status) => return status,
    };
    let Some(units) = with_mutation(&mutation, |graph| {
        graph.initialized = false;
        graph.units()
    }) else {
        return INVALID_AUDIO_UNIT;
    };
    for unit in units {
        // SAFETY: a unit this module made through `coreaudio`.
        unsafe { coreaudio::AudioUnitUninitialize(unit) };
    }
    SUCCESS
}

/// `OSStatus AUGraphStart(AUGraph)` - start the output units, which is what
/// pulls the rest of the graph.
#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphStart(handle: *mut c_void) -> i32 {
    let mutation = match Mutation::begin(handle) {
        Ok(mutation) => mutation,
        Err(status) => return status,
    };
    let units = with_mutation(&mutation, |graph| {
        if !graph.initialized {
            return Err(CANNOT_DO_IN_CURRENT_CONTEXT);
        }
        graph.running = true;
        Ok(graph.units())
    });
    let units = match units {
        None => return INVALID_AUDIO_UNIT,
        Some(Err(status)) => {
            coreaudio::trace(format_args!("AUGraphStart({handle:p})"), status);
            return status;
        }
        Some(Ok(units)) => units,
    };
    let mut started = Vec::with_capacity(units.len());
    let mut status = SUCCESS;
    for unit in units {
        // SAFETY: a unit this module made through `coreaudio`.
        let one = unsafe { coreaudio::AudioOutputUnitStart(unit) };
        if one == SUCCESS {
            started.push(unit);
        } else if status == SUCCESS {
            status = one;
        }
    }
    if status != SUCCESS {
        for unit in started {
            // SAFETY: a unit this call just started.
            unsafe { coreaudio::AudioOutputUnitStop(unit) };
        }
        with_mutation(&mutation, |graph| {
            graph.running = false;
        });
    }
    coreaudio::trace(format_args!("AUGraphStart({handle:p})"), status);
    status
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphStop(handle: *mut c_void) -> i32 {
    let mutation = match Mutation::begin(handle) {
        Ok(mutation) => mutation,
        Err(status) => return status,
    };
    let Some(units) = with_mutation(&mutation, |graph| {
        graph.running = false;
        graph.units()
    }) else {
        return INVALID_AUDIO_UNIT;
    };
    for unit in units {
        // SAFETY: a unit this module made through `coreaudio`.
        unsafe { coreaudio::AudioOutputUnitStop(unit) };
    }
    coreaudio::trace(format_args!("AUGraphStop({handle:p})"), SUCCESS);
    SUCCESS
}

/// `OSStatus AUGraphUpdate(AUGraph, Boolean *)` - apply pending changes.
///
/// Everything here takes effect when it is asked for, so there is never
/// anything pending and the answer is always "done".
#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphUpdate(handle: *mut c_void, updated: *mut u8) -> i32 {
    if with_graph(handle, |_| ()).is_none() {
        return INVALID_AUDIO_UNIT;
    }
    if !updated.is_null() {
        // SAFETY: a writable byte, as just checked.
        unsafe { *updated = 1 };
    }
    SUCCESS
}

/// `OSStatus AUGraphIsRunning(AUGraph, Boolean *)` and its two siblings.
#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphIsRunning(handle: *mut c_void, running: *mut u8) -> i32 {
    let Some(is) = with_graph(handle, |graph| graph.running) else {
        return INVALID_AUDIO_UNIT;
    };
    if !running.is_null() {
        // SAFETY: a writable byte, as just checked.
        unsafe { *running = is as u8 };
    }
    SUCCESS
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphIsOpen(handle: *mut c_void, open: *mut u8) -> i32 {
    let Some(is) = with_graph(handle, |graph| graph.open) else {
        return INVALID_AUDIO_UNIT;
    };
    if !open.is_null() {
        // SAFETY: a writable byte, as just checked.
        unsafe { *open = is as u8 };
    }
    SUCCESS
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn AUGraphIsInitialized(handle: *mut c_void, initialized: *mut u8) -> i32 {
    let Some(is) = with_graph(handle, |graph| graph.initialized) else {
        return INVALID_AUDIO_UNIT;
    };
    if !initialized.is_null() {
        // SAFETY: a writable byte, as just checked.
        unsafe { *initialized = is as u8 };
    }
    SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;

    #[test]
    fn closing_keeps_nodes_but_removing_them_does_not() {
        let description = ComponentDescription {
            kind: u32::from_be_bytes(*b"aufc"),
            subtype: u32::from_be_bytes(*b"conv"),
            ..Default::default()
        };
        let (mut graph, mut node, mut unit) = (null_mut(), 0, null_mut());
        unsafe {
            assert_eq!(NewAUGraph(&mut graph), SUCCESS);
            assert_eq!(AUGraphAddNode(graph, &description, &mut node), SUCCESS);
            assert_eq!(AUGraphOpen(graph), SUCCESS);
            assert_eq!(AUGraphNodeInfo(graph, node, null_mut(), &mut unit), SUCCESS);
            assert!(!unit.is_null());
            assert_eq!(AUGraphClose(graph), SUCCESS);
            assert_eq!(AUGraphNodeInfo(graph, node, null_mut(), &mut unit), SUCCESS);
            assert!(unit.is_null());
            assert_eq!(AUGraphRemoveNode(graph, node), SUCCESS);
            assert_eq!(AUGraphRemoveNode(graph, node), NODE_NOT_FOUND);
            assert_eq!(DisposeAUGraph(graph), SUCCESS);
        }
    }

    #[test]
    fn render_callback_can_query_graph_without_deadlocking_on_unit_updates() {
        use std::sync::atomic::{AtomicBool, Ordering};

        #[repr(C)]
        struct AudioBuffer {
            channels: u32,
            byte_size: u32,
            data: *mut c_void,
        }

        #[repr(C)]
        struct AudioBufferList {
            count: u32,
            buffers: [AudioBuffer; 2],
        }

        struct State {
            graph: *mut c_void,
            node: Node,
            queried: AtomicBool,
        }

        unsafe extern "C" fn query_graph(
            ref_con: *mut c_void,
            _flags: *mut u32,
            _stamp: *const c_void,
            _bus: u32,
            _frames: u32,
            _buffers: *mut c_void,
        ) -> i32 {
            let state = unsafe { &*(ref_con as *const State) };
            let (mut open, mut init, mut running, mut unit) = (0u8, 0u8, 0u8, null_mut());
            unsafe {
                assert_eq!(AUGraphIsOpen(state.graph, &mut open), SUCCESS);
                assert_eq!(AUGraphIsInitialized(state.graph, &mut init), SUCCESS);
                assert_eq!(AUGraphIsRunning(state.graph, &mut running), SUCCESS);
                assert_eq!(
                    AUGraphNodeInfo(state.graph, state.node, null_mut(), &mut unit),
                    SUCCESS
                );
            }
            assert_eq!(open, 1);
            assert_eq!(init, 1);
            assert_eq!(running, 0);
            assert!(!unit.is_null());
            state.queried.store(true, Ordering::SeqCst);
            SUCCESS
        }

        let description = ComponentDescription {
            kind: u32::from_be_bytes(*b"aufc"),
            subtype: u32::from_be_bytes(*b"conv"),
            ..Default::default()
        };
        let (mut graph, mut node, mut unit) = (null_mut(), 0, null_mut());
        unsafe {
            assert_eq!(NewAUGraph(&mut graph), SUCCESS);
            assert_eq!(AUGraphAddNode(graph, &description, &mut node), SUCCESS);
            assert_eq!(AUGraphOpen(graph), SUCCESS);
            assert_eq!(AUGraphNodeInfo(graph, node, null_mut(), &mut unit), SUCCESS);
            assert_eq!(AUGraphInitialize(graph), SUCCESS);

            let state = State {
                graph,
                node,
                queried: AtomicBool::new(false),
            };
            let cb: [*mut c_void; 2] = [
                query_graph as *mut c_void,
                (&raw const state).cast_mut().cast(),
            ];
            assert_eq!(
                AUGraphSetNodeInputCallback(graph, node, 0, cb.as_ptr().cast()),
                SUCCESS
            );

            let mut left = [0f32; 8];
            let mut right = [0f32; 8];
            let mut list = AudioBufferList {
                count: 2,
                buffers: [
                    AudioBuffer {
                        channels: 1,
                        byte_size: std::mem::size_of_val(&left) as u32,
                        data: left.as_mut_ptr().cast(),
                    },
                    AudioBuffer {
                        channels: 1,
                        byte_size: std::mem::size_of_val(&right) as u32,
                        data: right.as_mut_ptr().cast(),
                    },
                ],
            };
            let mut flags = 0u32;
            let stamp = [0u8; 64];
            assert_eq!(
                coreaudio::AudioUnitRender(
                    unit,
                    &mut flags,
                    stamp.as_ptr().cast(),
                    0,
                    8,
                    (&raw mut list).cast(),
                ),
                SUCCESS
            );
            assert!(state.queried.load(Ordering::SeqCst));

            assert_eq!(AUGraphDisconnectNodeInput(graph, node, 0), SUCCESS);
            assert_eq!(AUGraphUninitialize(graph), SUCCESS);
            assert_eq!(AUGraphClose(graph), SUCCESS);
            assert_eq!(DisposeAUGraph(graph), SUCCESS);
        }
    }

    /// A change owns the graph while it is out of the lock: a second change is
    /// told so rather than committing a snapshot the first has invalidated,
    /// while a read-only query still answers without waiting.
    #[test]
    fn a_change_in_flight_refuses_another_but_not_a_query() {
        use std::sync::{Arc, Barrier};

        let description = ComponentDescription {
            kind: u32::from_be_bytes(*b"aufc"),
            subtype: u32::from_be_bytes(*b"conv"),
            ..Default::default()
        };
        let (mut graph, mut node) = (null_mut(), 0);
        unsafe {
            assert_eq!(NewAUGraph(&mut graph), SUCCESS);
            assert_eq!(AUGraphAddNode(graph, &description, &mut node), SUCCESS);
            assert_eq!(AUGraphOpen(graph), SUCCESS);
            assert_eq!(AUGraphInitialize(graph), SUCCESS);
        }

        let held = Mutation::begin(graph).expect("the graph is free");
        let (entered, finished) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
        let address = graph as usize;
        let thread = {
            let (entered, finished) = (Arc::clone(&entered), Arc::clone(&finished));
            std::thread::spawn(move || {
                let handle = address as *mut c_void;
                let mut running = 0u8;
                entered.wait();
                let query = unsafe { AUGraphIsRunning(handle, &mut running) };
                let mut open = 0;
                let mut initialized = 0;
                let mut unit = null_mut();
                let is_open = unsafe { AUGraphIsOpen(handle, &mut open) };
                let is_initialized = unsafe { AUGraphIsInitialized(handle, &mut initialized) };
                let node_info = unsafe { AUGraphNodeInfo(handle, node, null_mut(), &mut unit) };
                let start = unsafe { AUGraphStart(handle) };
                let stop = unsafe { AUGraphStop(handle) };
                let callback: [*mut c_void; 2] = [null_mut(), null_mut()];
                let set_callback = unsafe {
                    AUGraphSetNodeInputCallback(handle, node, 0, callback.as_ptr().cast())
                };
                let description = ComponentDescription::default();
                let mut added_node = 0;
                let add_node = unsafe { AUGraphAddNode(handle, &description, &mut added_node) };
                let open_graph = unsafe { AUGraphOpen(handle) };
                let dispose = unsafe { DisposeAUGraph(handle) };
                finished.wait();
                (
                    query,
                    running,
                    is_open,
                    open,
                    is_initialized,
                    initialized,
                    node_info,
                    unit as usize,
                    start,
                    stop,
                    set_callback,
                    add_node,
                    open_graph,
                    dispose,
                )
            })
        };
        entered.wait();
        finished.wait();
        drop(held);
        let (
            query,
            running,
            is_open,
            open,
            is_initialized,
            initialized,
            node_info,
            unit,
            start,
            stop,
            set_callback,
            add_node,
            open_graph,
            dispose,
        ) = thread.join().unwrap();
        assert_eq!(query, SUCCESS);
        assert_eq!(running, 0);
        assert_eq!(is_open, SUCCESS);
        assert_eq!(open, 1);
        assert_eq!(is_initialized, SUCCESS);
        assert_eq!(initialized, 1);
        assert_eq!(node_info, SUCCESS);
        assert_ne!(unit, 0);
        assert_eq!(start, CANNOT_DO_IN_CURRENT_CONTEXT);
        assert_eq!(stop, CANNOT_DO_IN_CURRENT_CONTEXT);
        assert_eq!(set_callback, CANNOT_DO_IN_CURRENT_CONTEXT);
        assert_eq!(add_node, CANNOT_DO_IN_CURRENT_CONTEXT);
        assert_eq!(open_graph, CANNOT_DO_IN_CURRENT_CONTEXT);
        assert_eq!(dispose, CANNOT_DO_IN_CURRENT_CONTEXT);

        unsafe {
            assert_eq!(AUGraphStart(graph), SUCCESS);
            assert_eq!(AUGraphStop(graph), SUCCESS);
            assert_eq!(DisposeAUGraph(graph), SUCCESS);
        }
    }

    /// Moving one source to another bus of the same mixer must let go of the
    /// bus it fed: a mixer still holding both pulls the voice twice per cycle,
    /// which is a doubled, phase-shifted copy of every sound.
    #[test]
    fn reconnecting_a_source_to_another_bus_releases_the_first() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[repr(C)]
        struct AudioBuffer {
            channels: u32,
            byte_size: u32,
            data: *mut c_void,
        }

        #[repr(C)]
        struct AudioBufferList {
            count: u32,
            buffers: [AudioBuffer; 2],
        }

        static PULLS: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn count_pull(
            _ref_con: *mut c_void,
            _flags: *mut u32,
            _stamp: *const c_void,
            _bus: u32,
            _frames: u32,
            _buffers: *mut c_void,
        ) -> i32 {
            PULLS.fetch_add(1, Ordering::SeqCst);
            SUCCESS
        }

        const FRAMES: usize = 4;
        const ELEMENT_COUNT: u32 = 11;
        const INPUT_SCOPE: u32 = 1;

        let source_description = ComponentDescription {
            kind: u32::from_be_bytes(*b"aufc"),
            subtype: u32::from_be_bytes(*b"conv"),
            ..Default::default()
        };
        let mixer_description = ComponentDescription {
            kind: coreaudio::mixer::TYPE_MIXER,
            subtype: coreaudio::mixer::SUBTYPES[2],
            ..Default::default()
        };
        let (mut graph, mut source, mut mixer, mut mixer_unit) = (null_mut(), 0, 0, null_mut());
        let callback: [*mut c_void; 2] = [count_pull as *mut c_void, null_mut()];
        let buses: u32 = 2;
        let mut left = [0f32; FRAMES];
        let mut right = [0f32; FRAMES];
        let mut list = AudioBufferList {
            count: 2,
            buffers: [
                AudioBuffer {
                    channels: 1,
                    byte_size: (FRAMES * std::mem::size_of::<f32>()) as u32,
                    data: left.as_mut_ptr().cast(),
                },
                AudioBuffer {
                    channels: 1,
                    byte_size: (FRAMES * std::mem::size_of::<f32>()) as u32,
                    data: right.as_mut_ptr().cast(),
                },
            ],
        };
        let mut render = |unit: *mut c_void| unsafe {
            coreaudio::AudioUnitRender(
                unit,
                null_mut(),
                std::ptr::null(),
                0,
                FRAMES as u32,
                (&raw mut list).cast(),
            )
        };

        unsafe {
            assert_eq!(NewAUGraph(&mut graph), SUCCESS);
            assert_eq!(
                AUGraphAddNode(graph, &source_description, &mut source),
                SUCCESS
            );
            assert_eq!(
                AUGraphAddNode(graph, &mixer_description, &mut mixer),
                SUCCESS
            );
            assert_eq!(AUGraphOpen(graph), SUCCESS);
            assert_eq!(
                AUGraphNodeInfo(graph, mixer, null_mut(), &mut mixer_unit),
                SUCCESS
            );
            assert_eq!(
                coreaudio::property::AudioUnitSetProperty(
                    mixer_unit,
                    ELEMENT_COUNT,
                    INPUT_SCOPE,
                    0,
                    (&raw const buses).cast(),
                    std::mem::size_of::<u32>() as u32,
                ),
                SUCCESS
            );
            assert_eq!(
                AUGraphSetNodeInputCallback(graph, source, 0, callback.as_ptr().cast()),
                SUCCESS
            );
            PULLS.store(0, Ordering::SeqCst);
            assert_eq!(AUGraphConnectNodeInput(graph, source, 0, mixer, 0), SUCCESS);
            assert_eq!(render(mixer_unit), SUCCESS);
            assert_eq!(PULLS.load(Ordering::SeqCst), 1);

            // The same source, on the mixer's other bus.
            assert_eq!(AUGraphConnectNodeInput(graph, source, 0, mixer, 1), SUCCESS);
            assert_eq!(render(mixer_unit), SUCCESS);
            assert_eq!(PULLS.load(Ordering::SeqCst), 2);

            let fed = with_graph(graph, |graph| {
                graph
                    .connections
                    .iter()
                    .filter(|c| c.source == source)
                    .map(|c| c.destination_bus)
                    .collect::<Vec<_>>()
            })
            .expect("the graph");
            assert_eq!(fed, [1]);

            assert_eq!(DisposeAUGraph(graph), SUCCESS);
        }
    }
}

exports::exports! {
    functions {
        "NewAUGraph" => NewAUGraph,
        "DisposeAUGraph" => DisposeAUGraph,
        "AUGraphOpen" => AUGraphOpen,
        "AUGraphClose" => AUGraphClose,
        "AUGraphRemoveNode" => AUGraphRemoveNode,
        "AUGraphSetNodeInputCallback" => AUGraphSetNodeInputCallback,
        "AUGraphAddNode" => AUGraphAddNode,
        "AUGraphNodeInfo" => AUGraphNodeInfo,
        "AUGraphConnectNodeInput" => AUGraphConnectNodeInput,
        "AUGraphDisconnectNodeInput" => AUGraphDisconnectNodeInput,
        "AUGraphInitialize" => AUGraphInitialize,
        "AUGraphUninitialize" => AUGraphUninitialize,
        "AUGraphStart" => AUGraphStart,
        "AUGraphStop" => AUGraphStop,
        "AUGraphUpdate" => AUGraphUpdate,
        "AUGraphIsRunning" => AUGraphIsRunning,
        "AUGraphIsOpen" => AUGraphIsOpen,
        "AUGraphIsInitialized" => AUGraphIsInitialized,
    }
}
