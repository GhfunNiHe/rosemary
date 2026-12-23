//! Minimal GameKit: the classes and error domain a guest binds at load time.
//!
//! No Game Center service exists on the host, so the local player is never
//! authenticated and completion blocks receive `GKErrorNotAuthenticated`.

use std::cell::UnsafeCell;
use std::ffi::{CStr, c_void};
use std::sync::{Mutex, OnceLock};

use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

/// Install instance methods on a class.
macro_rules! methods {
    ($class:expr, { $( $sel:literal => $imp:expr, $types:literal );* $(;)? }) => {{
        let class: &'static Class = $class;
        $(
            class.replace_method(
                objc::sel::get($sel),
                $imp as *const c_void,
                $types,
            );
        )*
    }};
}

/// Install class methods on a metaclass.
macro_rules! class_methods {
    ($class:expr, { $( $sel:literal => $imp:expr, $types:literal );* $(;)? }) => {{
        let metaclass = $class.metaclass();
        $(
            metaclass.replace_method(
                objc::sel::get($sel),
                $imp as *const c_void,
                $types,
            );
        )*
    }};
}

const PLAYER: &CStr = c"GKPlayer";
const LOCAL_PLAYER: &CStr = c"GKLocalPlayer";
const ACHIEVEMENT: &CStr = c"GKAchievement";
const ACHIEVEMENT_DESCRIPTION: &CStr = c"GKAchievementDescription";
const DIALOG_CONTROLLER: &CStr = c"GKDialogController";
const GAME_CENTER_VIEW_CONTROLLER: &CStr = c"GKGameCenterViewController";
const MATCH_REQUEST: &CStr = c"GKMatchRequest";
const MATCHMAKER: &CStr = c"GKMatchmaker";
const MATCHMAKER_VIEW_CONTROLLER: &CStr = c"GKMatchmakerViewController";

/// Every GameKit class this crate exports.
const CLASS_NAMES: &[&CStr] = &[
    PLAYER,
    LOCAL_PLAYER,
    ACHIEVEMENT,
    ACHIEVEMENT_DESCRIPTION,
    DIALOG_CONTROLLER,
    GAME_CENTER_VIEW_CONTROLLER,
    MATCH_REQUEST,
    MATCHMAKER,
    MATCHMAKER_VIEW_CONTROLLER,
];

/// Game Center's error domain, whose string constant is its own name.
const ERROR_DOMAIN: &str = "GKErrorDomain";
/// `GKErrorNotAuthenticated`: no local player is signed in.
const GK_ERROR_NOT_AUTHENTICATED: i64 = 6;
/// `DISPATCH_QUEUE_PRIORITY_DEFAULT`.
const GLOBAL_QUEUE_DEFAULT: i64 = 0;
/// `dispatch_get_global_queue`'s flags argument.
const GLOBAL_QUEUE_FLAGS: u64 = 0;
/// Objective-C `NO`.
const NO: u8 = 0;
/// Objective-C `YES`.
#[cfg(test)]
const YES: u8 = 1;
/// The percentage at which `GKAchievement.isCompleted` becomes true.
const COMPLETED_PERCENT: f64 = 100.0;
/// Apple's default `GKMatchRequest` player range.
const DEFAULT_PLAYERS: usize = 2;

/// State of the local player singleton.
struct LocalPlayerState {
    authenticate_handler: Mutex<usize>,
}

impl Default for LocalPlayerState {
    fn default() -> Self {
        Self {
            authenticate_handler: Mutex::new(0),
        }
    }
}

impl Drop for LocalPlayerState {
    fn drop(&mut self) {
        let handler = std::mem::take(
            self.authenticate_handler
                .get_mut()
                .unwrap_or_else(|e| e.into_inner()),
        );
        if handler != 0 {
            let _pool = Pool::push();
            // A block's dispose helper is guest code.
            darwin::call_as_darwin!(objc::block::release(handler as Id));
        }
    }
}

/// A zeroing weak reference to an object (window or delegate), safe on shared objects.
struct PointerState(Mutex<Box<UnsafeCell<Id>>>);

impl PointerState {
    fn new() -> Self {
        let slot = Box::new(UnsafeCell::new(std::ptr::null_mut()));
        objc::arc::init_weak(slot.get(), std::ptr::null_mut());
        Self(Mutex::new(slot))
    }

    fn get(&self) -> Id {
        let slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let retained = objc::arc::load_weak_retained(slot.get());
        objc::arc::autorelease(retained)
    }

    fn set(&self, value: Id) {
        let slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        objc::arc::store_weak(slot.get(), value);
    }
}

impl Drop for PointerState {
    fn drop(&mut self) {
        let slot = self.0.get_mut().unwrap_or_else(|e| e.into_inner());
        objc::arc::destroy_weak(slot.get());
    }
}

// SAFETY: the weak slot is heap-allocated and guarded by a `Mutex`.
unsafe impl Send for PointerState {}
// SAFETY: all accesses to the weak slot are serialized by the `Mutex`.
unsafe impl Sync for PointerState {}

/// State of a `GKAchievement`, filled in by `-init`.
#[derive(Default)]
struct AchievementState {
    identifier: Mutex<Option<String>>,
    percent_complete: Mutex<f64>,
    shows_completion_banner: Mutex<u8>,
}

/// State of a `GKMatchRequest`, filled in by `-init`.
struct MatchRequestState {
    min_players: Mutex<usize>,
    max_players: Mutex<usize>,
    player_group: Mutex<usize>,
    player_attributes: Mutex<u32>,
    default_number_of_players: Mutex<usize>,
}

impl Default for MatchRequestState {
    fn default() -> Self {
        Self {
            min_players: Mutex::new(DEFAULT_PLAYERS),
            max_players: Mutex::new(DEFAULT_PLAYERS),
            player_group: Mutex::new(0),
            player_attributes: Mutex::new(0),
            default_number_of_players: Mutex::new(0),
        }
    }
}

/// Shared state of a boxed instance.
///
/// # Safety
///
/// `object` must be null or a live instance of `class`, registered for `T`.
/// `T` must protect its fields with interior mutability.
unsafe fn state<'a, T: 'static>(object: Id, class: &'static Class) -> Option<&'a T> {
    // SAFETY: `foundation::boxed::contents_ref` verifies `object`'s class and
    // returns a shared reference without creating an aliasing `&mut T`.
    unsafe { foundation::boxed::contents_ref::<T>(object, class) }
}

/// A registered GameKit class by name.
fn class(name: &'static CStr) -> &'static Class {
    objc::class::lookup(name).expect("GameKit class is registered")
}

fn player_class() -> &'static Class {
    class(PLAYER)
}

fn local_player_class() -> &'static Class {
    class(LOCAL_PLAYER)
}

fn achievement_class() -> &'static Class {
    class(ACHIEVEMENT)
}

fn dialog_controller_class() -> &'static Class {
    class(DIALOG_CONTROLLER)
}

fn match_request_class() -> &'static Class {
    class(MATCH_REQUEST)
}

/// An autorelease pool popped on drop, even when the callback unwinds.
struct Pool(*mut c_void);

impl Pool {
    fn push() -> Self {
        Self(objc::arc::pool_push())
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        objc::arc::pool_pop(self.0);
    }
}

/// Install this crate's classes and methods. Idempotent.
pub fn bootstrap() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        foundation::bootstrap();
        let player = corefoundation::base::abstract_class(PLAYER, None);
        foundation::boxed::register::<LocalPlayerState>(LOCAL_PLAYER, Some(player));
        foundation::boxed::register::<AchievementState>(ACHIEVEMENT, None);
        corefoundation::base::abstract_class(ACHIEVEMENT_DESCRIPTION, None);
        foundation::boxed::register::<PointerState>(DIALOG_CONTROLLER, None);
        foundation::boxed::register::<PointerState>(GAME_CENTER_VIEW_CONTROLLER, None);
        foundation::boxed::register::<MatchRequestState>(MATCH_REQUEST, None);
        corefoundation::base::abstract_class(MATCHMAKER, None);
        foundation::boxed::register::<PointerState>(MATCHMAKER_VIEW_CONTROLLER, None);
        install_player();
        install_local_player();
        install_achievement();
        install_achievement_description();
        install_dialog_controller();
        install_game_center_view_controller();
        install_match_request();
        install_matchmaker();
        install_matchmaker_view_controller();
    });
}

/// The Objective-C class objects and constants exported by GameKit.framework.
pub fn data_symbols() -> Vec<(String, u64)> {
    bootstrap();
    let mut out = corefoundation::base::named_string_globals(&[ERROR_DOMAIN]);
    for name in CLASS_NAMES {
        let class = class(name);
        let symbol = name.to_str().expect("ASCII class name");
        out.push((
            format!("_OBJC_CLASS_$_{symbol}"),
            objc::class::ptr(class) as usize as u64,
        ));
        out.push((
            format!("_OBJC_METACLASS_$_{symbol}"),
            objc::class::ptr(class.metaclass()) as usize as u64,
        ));
    }
    out
}

/// An error for a Game Center operation nobody is signed in to perform.
fn not_authenticated_error() -> Id {
    foundation::error::make(
        ERROR_DOMAIN,
        GK_ERROR_NOT_AUTHENTICATED,
        "Game Center is not authenticated",
    )
}

/// Which block signature a queued completion has.
#[derive(Clone, Copy)]
enum CompletionKind {
    /// `void (^)(id, NSError *)`.
    ObjectAndError,
    /// `void (^)(NSError *)`.
    ErrorOnly,
}

/// A copied completion block and its calling convention.
struct Completion {
    handler: Id,
    kind: CompletionKind,
}

/// Deliver an owned, already-copied completion block on a global queue.
///
/// Answers are asynchronous on macOS too: callers can hold a lock around
/// submitting a request that the completion takes, so calling inline deadlocks.
/// Takes ownership of `handler` and releases it after invocation.
fn dispatch_completion(handler: Id, kind: CompletionKind) {
    if handler.is_null() {
        return;
    }
    let pending = Box::new(Completion { handler, kind });
    // SAFETY: `run_completion` takes back the box exactly once.
    unsafe {
        darwin::dispatch::queue::async_f(
            darwin::dispatch::queue::get_global_queue(GLOBAL_QUEUE_DEFAULT, GLOBAL_QUEUE_FLAGS),
            Box::into_raw(pending) as u64,
            run_completion as *const () as u64,
        )
    };
}

/// Invoke a copied completion block inside an autorelease pool as Darwin code.
///
/// # Safety
///
/// `context` is the box `dispatch_completion` leaked, consumed once here.
unsafe extern "C" fn run_completion(context: *mut c_void) {
    // SAFETY: the caller's obligation.
    let pending = *unsafe { Box::from_raw(context.cast::<Completion>()) };
    let _pool = Pool::push();
    // SAFETY: `pending.handler` is a copied, live block literal.
    if let Some(invoke) = unsafe { objc::block::invoke(pending.handler) } {
        let error = not_authenticated_error();
        match pending.kind {
            CompletionKind::ObjectAndError => {
                // SAFETY: `void (^)(id, NSError *)`; the first argument is nil
                // because there is no authenticated player or achievement list.
                let f: unsafe extern "C" fn(Id, Id, Id) = unsafe { std::mem::transmute(invoke) };
                unsafe { darwin::call_as_darwin!(f(pending.handler, std::ptr::null_mut(), error)) };
            }
            CompletionKind::ErrorOnly => {
                // SAFETY: `void (^)(NSError *)`.
                let f: unsafe extern "C" fn(Id, Id) = unsafe { std::mem::transmute(invoke) };
                unsafe { darwin::call_as_darwin!(f(pending.handler, error)) };
            }
        }
    }
    // A block's dispose helper is guest code, so release it as Darwin code.
    darwin::call_as_darwin!(objc::block::release(pending.handler));
}

/// `GKPlayer` identity accessors: nil for an unauthenticated player.
unsafe extern "C" fn nil_identity(_receiver: Id, _sel: Sel) -> Id {
    std::ptr::null_mut()
}

fn install_player() {
    methods!(player_class(), {
        "playerID" => nil_identity, c"@16@0:8";
        "gamePlayerID" => nil_identity, c"@16@0:8";
        "teamPlayerID" => nil_identity, c"@16@0:8";
        "alias" => nil_identity, c"@16@0:8";
        "displayName" => nil_identity, c"@16@0:8";
    });
}

/// `+[GKLocalPlayer localPlayer]`: an immortal singleton a guest can release.
unsafe extern "C" fn local_player(_class: Id, _sel: Sel) -> Id {
    static LOCAL: OnceLock<usize> = OnceLock::new();
    *LOCAL.get_or_init(|| {
        let player = foundation::boxed::make(local_player_class(), LocalPlayerState::default());
        objc::arc::make_immortal(player);
        player as usize
    }) as Id
}

/// No Game Center restrictions or account exist on this host.
unsafe extern "C" fn no(_receiver: Id, _sel: Sel) -> u8 {
    NO
}

unsafe extern "C" fn authenticate_handler(receiver: Id, _sel: Sel) -> Id {
    let Some(player) = (unsafe { state::<LocalPlayerState>(receiver, local_player_class()) })
    else {
        return std::ptr::null_mut();
    };
    let copied = {
        let slot = player
            .authenticate_handler
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let ptr = *slot as Id;
        if ptr.is_null() {
            std::ptr::null_mut()
        } else {
            // Copy while holding the lock so concurrent clear/replace cannot free it first.
            darwin::call_as_darwin!(objc::block::copy(ptr))
        }
    };
    objc::arc::autorelease(copied)
}

/// `-setAuthenticateHandler:` copies the block and answers it asynchronously.
///
/// There is no Game Center to sign in to, so `viewController` is nil and the
/// error is always `GKErrorNotAuthenticated`.
unsafe extern "C" fn set_authenticate_handler(receiver: Id, _sel: Sel, handler: Id) {
    let Some(player) = (unsafe { state::<LocalPlayerState>(receiver, local_player_class()) })
    else {
        return;
    };
    // Create two independent copies before locking so copy helpers cannot
    // deadlock on the slot mutex and the dispatched copy outlives replacement.
    let (stored, dispatch_copy) = if handler.is_null() {
        (std::ptr::null_mut(), std::ptr::null_mut())
    } else {
        darwin::call_as_darwin!({
            let _pool = Pool::push();
            (objc::block::copy(handler), objc::block::copy(handler))
        })
    };
    let previous = {
        let mut slot = player
            .authenticate_handler
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *slot, stored as usize) as Id
    };
    if !previous.is_null() {
        // Release outside the lock: a dispose helper is guest code that may re-enter.
        let _pool = Pool::push();
        darwin::call_as_darwin!(objc::block::release(previous));
    }
    dispatch_completion(dispatch_copy, CompletionKind::ObjectAndError);
}

fn install_local_player() {
    class_methods!(local_player_class(), {
        "localPlayer" => local_player, c"@16@0:8";
    });
    methods!(local_player_class(), {
        "isAuthenticated" => no, c"c16@0:8";
        "isUnderage" => no, c"c16@0:8";
        "isMultiplayerGamingRestricted" => no, c"c16@0:8";
        "isPersonalizedCommunicationRestricted" => no, c"c16@0:8";
        "authenticateHandler" => authenticate_handler, c"@?16@0:8";
        "setAuthenticateHandler:" => set_authenticate_handler, c"v24@0:8@?16";
    });
}

/// An `NSString` as Rust text, or `None` for nil or another object.
///
/// # Safety
///
/// `object` must be null or a live string.
unsafe fn text_of(object: Id) -> Option<String> {
    // SAFETY: the caller's obligation.
    unsafe { corefoundation::string::as_string(object as corefoundation::base::CFTypeRef) }
        .map(|s| String::from_utf16_lossy(&s.utf16()))
}

/// Rust text as an autoreleased `NSString`.
fn autoreleased_text(text: &str) -> Id {
    objc::arc::autorelease(foundation::string::from_str(text))
}

/// `-initWithIdentifier:` and `-initWithIdentifier:player:`: the player is
/// ignored because no player is authenticated.
unsafe extern "C" fn achievement_init_with_identifier(
    receiver: Id,
    _sel: Sel,
    identifier: Id,
) -> Id {
    // SAFETY: a freshly allocated instance of a boxed class.
    unsafe { foundation::boxed::fill(receiver, AchievementState::default()) };
    set_achievement_identifier(receiver, identifier);
    receiver
}

unsafe extern "C" fn achievement_init_with_identifier_player(
    receiver: Id,
    _sel: Sel,
    identifier: Id,
    _player: Id,
) -> Id {
    // SAFETY: forwarding to the designated initializer on the same receiver.
    unsafe {
        achievement_init_with_identifier(
            receiver,
            objc::sel::get("initWithIdentifier:"),
            identifier,
        )
    }
}

fn set_achievement_identifier(receiver: Id, identifier: Id) {
    // SAFETY: the receiver is an instance of the boxed class.
    let Some(achievement) = (unsafe { state::<AchievementState>(receiver, achievement_class()) })
    else {
        return;
    };
    // SAFETY: the caller's string.
    let text = unsafe { text_of(identifier) };
    *achievement
        .identifier
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = text;
}

unsafe extern "C" fn achievement_identifier(receiver: Id, _sel: Sel) -> Id {
    let Some(text) =
        unsafe { state::<AchievementState>(receiver, achievement_class()) }.and_then(|a| {
            a.identifier
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        })
    else {
        return std::ptr::null_mut();
    };
    autoreleased_text(&text)
}

unsafe extern "C" fn achievement_set_identifier(receiver: Id, _sel: Sel, identifier: Id) {
    set_achievement_identifier(receiver, identifier);
}

unsafe extern "C" fn achievement_percent_complete(receiver: Id, _sel: Sel) -> f64 {
    unsafe { state::<AchievementState>(receiver, achievement_class()) }.map_or(0.0, |a| {
        *a.percent_complete.lock().unwrap_or_else(|e| e.into_inner())
    })
}

unsafe extern "C" fn achievement_set_percent_complete(receiver: Id, _sel: Sel, percent: f64) {
    if let Some(achievement) = unsafe { state::<AchievementState>(receiver, achievement_class()) } {
        *achievement
            .percent_complete
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = percent;
    }
}

unsafe extern "C" fn achievement_is_completed(receiver: Id, _sel: Sel) -> u8 {
    // SAFETY: reading percentComplete from the same receiver.
    u8::from(
        unsafe { achievement_percent_complete(receiver, objc::sel::get("percentComplete")) }
            >= COMPLETED_PERCENT,
    )
}

unsafe extern "C" fn achievement_shows_completion_banner(receiver: Id, _sel: Sel) -> u8 {
    unsafe { state::<AchievementState>(receiver, achievement_class()) }.map_or(NO, |a| {
        *a.shows_completion_banner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    })
}

unsafe extern "C" fn achievement_set_shows_completion_banner(receiver: Id, _sel: Sel, shows: u8) {
    if let Some(achievement) = unsafe { state::<AchievementState>(receiver, achievement_class()) } {
        *achievement
            .shows_completion_banner
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = shows;
    }
}

unsafe extern "C" fn load_achievements(_class: Id, _sel: Sel, handler: Id) {
    dispatch_completion(objc::block::copy(handler), CompletionKind::ObjectAndError);
}

unsafe extern "C" fn report_achievements(_class: Id, _sel: Sel, _achievements: Id, handler: Id) {
    dispatch_completion(objc::block::copy(handler), CompletionKind::ErrorOnly);
}

unsafe extern "C" fn reset_achievements(_class: Id, _sel: Sel, handler: Id) {
    dispatch_completion(objc::block::copy(handler), CompletionKind::ErrorOnly);
}

fn install_achievement() {
    class_methods!(achievement_class(), {
        "loadAchievementsWithCompletionHandler:" => load_achievements, c"v24@0:8@?16";
        "reportAchievements:withCompletionHandler:" => report_achievements, c"v32@0:8@16@?24";
        "resetAchievementsWithCompletionHandler:" => reset_achievements, c"v24@0:8@?16";
    });
    methods!(achievement_class(), {
        "initWithIdentifier:" => achievement_init_with_identifier, c"@24@0:8@16";
        "initWithIdentifier:player:" => achievement_init_with_identifier_player, c"@32@0:8@16@24";
        "identifier" => achievement_identifier, c"@16@0:8";
        "setIdentifier:" => achievement_set_identifier, c"v24@0:8@16";
        "percentComplete" => achievement_percent_complete, c"d16@0:8";
        "setPercentComplete:" => achievement_set_percent_complete, c"v24@0:8d16";
        "isCompleted" => achievement_is_completed, c"c16@0:8";
        "showsCompletionBanner" => achievement_shows_completion_banner, c"c16@0:8";
        "setShowsCompletionBanner:" => achievement_set_shows_completion_banner, c"v20@0:8c16";
    });
}

unsafe extern "C" fn load_achievement_descriptions(_class: Id, _sel: Sel, handler: Id) {
    dispatch_completion(objc::block::copy(handler), CompletionKind::ObjectAndError);
}

fn install_achievement_description() {
    class_methods!(class(ACHIEVEMENT_DESCRIPTION), {
        "loadAchievementDescriptionsWithCompletionHandler:" => load_achievement_descriptions, c"v24@0:8@?16";
    });
}

/// Generate the getter and setter of a weak object pointer property.
macro_rules! pointer_accessors {
    ($class_fn:ident, $getter:ident, $setter:ident) => {
        unsafe extern "C" fn $getter(receiver: Id, _sel: Sel) -> Id {
            // SAFETY: the receiver is an instance of the boxed class.
            unsafe { state::<PointerState>(receiver, $class_fn()) }
                .map_or(std::ptr::null_mut(), PointerState::get)
        }
        unsafe extern "C" fn $setter(receiver: Id, _sel: Sel, value: Id) {
            if receiver.is_null() {
                return;
            }
            // SAFETY: the receiver is an instance of the boxed class. Its
            // payload is filled eagerly in -init; setters never write it.
            if let Some(slot) = unsafe { state::<PointerState>(receiver, $class_fn()) } {
                slot.set(value);
            }
        }
    };
}

pointer_accessors!(
    dialog_controller_class,
    dialog_parent_window,
    dialog_set_parent_window
);
pointer_accessors!(
    game_center_view_controller_class,
    game_center_delegate,
    set_game_center_delegate
);
pointer_accessors!(
    matchmaker_view_controller_class,
    matchmaker_delegate,
    set_matchmaker_delegate
);

unsafe extern "C" fn pointer_state_init(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a freshly allocated instance of a boxed class.
    unsafe { foundation::boxed::fill(receiver, PointerState::new()) };
    receiver
}

/// No Game Center UI is available on the host.
unsafe extern "C" fn present_view_controller(_receiver: Id, _sel: Sel, _controller: Id) -> u8 {
    NO
}

unsafe extern "C" fn dismiss(_receiver: Id, _sel: Sel, _sender: Id) {}

/// `+[GKDialogController sharedDialogController]`: an immortal singleton.
unsafe extern "C" fn shared_dialog_controller(_class: Id, _sel: Sel) -> Id {
    static SHARED: OnceLock<usize> = OnceLock::new();
    *SHARED.get_or_init(|| {
        let controller = foundation::boxed::make(dialog_controller_class(), PointerState::new());
        objc::arc::make_immortal(controller);
        controller as usize
    }) as Id
}

fn install_dialog_controller() {
    class_methods!(dialog_controller_class(), {
        "sharedDialogController" => shared_dialog_controller, c"@16@0:8";
    });
    methods!(dialog_controller_class(), {
        "init" => pointer_state_init, c"@16@0:8";
        "parentWindow" => dialog_parent_window, c"@16@0:8";
        "setParentWindow:" => dialog_set_parent_window, c"v24@0:8@16";
        "presentViewController:" => present_view_controller, c"c24@0:8@16";
        "dismiss:" => dismiss, c"v24@0:8@16";
    });
}

fn game_center_view_controller_class() -> &'static Class {
    class(GAME_CENTER_VIEW_CONTROLLER)
}

fn install_game_center_view_controller() {
    methods!(game_center_view_controller_class(), {
        "init" => pointer_state_init, c"@16@0:8";
        "gameCenterDelegate" => game_center_delegate, c"@16@0:8";
        "setGameCenterDelegate:" => set_game_center_delegate, c"v24@0:8@16";
    });
}

unsafe extern "C" fn match_request_init(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a freshly allocated instance of a boxed class.
    unsafe { foundation::boxed::fill(receiver, MatchRequestState::default()) };
    receiver
}

/// Generate the getter and setter of a `GKMatchRequest` property.
macro_rules! match_request_property {
    ($getter:ident, $setter:ident, $field:ident, $ty:ty) => {
        unsafe extern "C" fn $getter(receiver: Id, _sel: Sel) -> $ty {
            // SAFETY: the receiver is an instance of the boxed class.
            unsafe { state::<MatchRequestState>(receiver, match_request_class()) }
                .map_or(0, |s| *s.$field.lock().unwrap_or_else(|e| e.into_inner()))
        }
        unsafe extern "C" fn $setter(receiver: Id, _sel: Sel, value: $ty) {
            // SAFETY: as above.
            if let Some(s) = unsafe { state::<MatchRequestState>(receiver, match_request_class()) }
            {
                *s.$field.lock().unwrap_or_else(|e| e.into_inner()) = value;
            }
        }
    };
}

match_request_property!(min_players, set_min_players, min_players, usize);
match_request_property!(max_players, set_max_players, max_players, usize);
match_request_property!(player_group, set_player_group, player_group, usize);
match_request_property!(
    player_attributes,
    set_player_attributes,
    player_attributes,
    u32
);
match_request_property!(
    default_number_of_players,
    set_default_number_of_players,
    default_number_of_players,
    usize
);

fn install_match_request() {
    methods!(match_request_class(), {
        "init" => match_request_init, c"@16@0:8";
        "minPlayers" => min_players, c"Q16@0:8";
        "setMinPlayers:" => set_min_players, c"v24@0:8Q16";
        "maxPlayers" => max_players, c"Q16@0:8";
        "setMaxPlayers:" => set_max_players, c"v24@0:8Q16";
        "playerGroup" => player_group, c"Q16@0:8";
        "setPlayerGroup:" => set_player_group, c"v24@0:8Q16";
        "playerAttributes" => player_attributes, c"I16@0:8";
        "setPlayerAttributes:" => set_player_attributes, c"v20@0:8I16";
        "defaultNumberOfPlayers" => default_number_of_players, c"Q16@0:8";
        "setDefaultNumberOfPlayers:" => set_default_number_of_players, c"v24@0:8Q16";
    });
}

/// `+[GKMatchmaker sharedMatchmaker]`: an immortal singleton.
unsafe extern "C" fn shared_matchmaker(_class: Id, _sel: Sel) -> Id {
    static SHARED: OnceLock<usize> = OnceLock::new();
    *SHARED.get_or_init(|| {
        let matchmaker = objc::object::create_instance(class(MATCHMAKER), 0);
        objc::arc::make_immortal(matchmaker);
        matchmaker as usize
    }) as Id
}

unsafe extern "C" fn cancel(_receiver: Id, _sel: Sel) {}

fn install_matchmaker() {
    class_methods!(class(MATCHMAKER), {
        "sharedMatchmaker" => shared_matchmaker, c"@16@0:8";
    });
    methods!(class(MATCHMAKER), {
        "cancel" => cancel, c"v16@0:8";
    });
}

fn matchmaker_view_controller_class() -> &'static Class {
    class(MATCHMAKER_VIEW_CONTROLLER)
}

fn install_matchmaker_view_controller() {
    methods!(matchmaker_view_controller_class(), {
        "init" => pointer_state_init, c"@16@0:8";
        "matchmakerDelegate" => matchmaker_delegate, c"@16@0:8";
        "setMatchmakerDelegate:" => set_matchmaker_delegate, c"v24@0:8@16";
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    const BLOCK_IS_GLOBAL: i32 = 1 << 28;
    const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

    /// The implementation of `name`, searching superclasses.
    ///
    /// # Safety
    ///
    /// `class` must be registered.
    unsafe fn imp(class: &'static Class, name: &str, instance: bool) -> *const c_void {
        bootstrap();
        let owner = if instance { class } else { class.metaclass() };
        owner
            .method(objc::sel::get(name))
            .unwrap_or_else(|| panic!("missing method {name}"))
            .implementation()
    }

    /// A global block literal, whose `_Block_copy` is a no-op.
    #[repr(C)]
    struct GlobalBlock {
        isa: *const c_void,
        flags: i32,
        reserved: i32,
        invoke: *const c_void,
        descriptor: *const c_void,
    }

    // SAFETY: a global block is immortal and outlives every thread that runs it.
    unsafe impl Sync for GlobalBlock {}

    impl GlobalBlock {
        fn id(&self) -> Id {
            self as *const GlobalBlock as Id
        }
    }

    fn global_block(invoke: *const c_void) -> GlobalBlock {
        objc::bootstrap();
        let isa = objc::class::lookup(c"__NSGlobalBlock__")
            .map(|c| objc::class::ptr(c) as *const c_void)
            .expect("objc::block registered the global block class");
        GlobalBlock {
            isa,
            flags: BLOCK_IS_GLOBAL,
            reserved: 0,
            invoke,
            descriptor: std::ptr::null(),
        }
    }

    /// A non-global stack block with real copy/dispose helpers, so `_Block_copy`
    /// and `_Block_release` run guest-visible capture lifecycle code.
    const BLOCK_HAS_COPY_DISPOSE: i32 = 1 << 25;
    const DEAD_MAGIC: usize = usize::MAX;
    const DROP_MAGIC: usize = 0x1234_5678_9abc_def0;
    const STRESS_GROUP: usize = 0;
    const DROP_GROUP: usize = 1;
    const BLOCK_GROUPS: usize = 2;

    #[repr(C)]
    struct HeapBlockDescriptor {
        reserved: usize,
        size: usize,
        copy: unsafe extern "C" fn(*mut c_void, *const c_void),
        dispose: unsafe extern "C" fn(*mut c_void),
    }

    #[repr(C)]
    struct HeapBlock {
        isa: *const c_void,
        flags: i32,
        reserved: i32,
        invoke: unsafe extern "C" fn(Id, Id, Id),
        descriptor: *const HeapBlockDescriptor,
        group: usize,
        magic: usize,
    }

    static HEAP_LIVE: [AtomicUsize; BLOCK_GROUPS] = [const { AtomicUsize::new(0) }; BLOCK_GROUPS];
    static HEAP_COPIES: [AtomicUsize; BLOCK_GROUPS] = [const { AtomicUsize::new(0) }; BLOCK_GROUPS];
    static HEAP_DISPOSES: [AtomicUsize; BLOCK_GROUPS] =
        [const { AtomicUsize::new(0) }; BLOCK_GROUPS];
    static HEAP_BAD_MAGIC: [AtomicUsize; BLOCK_GROUPS] =
        [const { AtomicUsize::new(0) }; BLOCK_GROUPS];

    unsafe extern "C" fn heap_block_copy(dest: *mut c_void, _src: *const c_void) {
        let block = dest.cast::<HeapBlock>();
        let (group, magic) = unsafe { ((*block).group, (*block).magic) };
        if magic == 0 || magic == DEAD_MAGIC {
            HEAP_BAD_MAGIC[group].fetch_add(1, Ordering::SeqCst);
            return;
        }
        HEAP_COPIES[group].fetch_add(1, Ordering::SeqCst);
        HEAP_LIVE[group].fetch_add(1, Ordering::SeqCst);
    }

    unsafe extern "C" fn heap_block_dispose(block: *mut c_void) {
        let block = block.cast::<HeapBlock>();
        let (group, magic) = unsafe { ((*block).group, (*block).magic) };
        if magic == 0 || magic == DEAD_MAGIC {
            HEAP_BAD_MAGIC[group].fetch_add(1, Ordering::SeqCst);
        }
        // Poison the capture so a use after dispose is observable.
        unsafe { (*block).magic = DEAD_MAGIC };
        HEAP_DISPOSES[group].fetch_add(1, Ordering::SeqCst);
        HEAP_LIVE[group].fetch_sub(1, Ordering::SeqCst);
    }

    static HEAP_DESCRIPTOR: HeapBlockDescriptor = HeapBlockDescriptor {
        reserved: 0,
        size: size_of::<HeapBlock>(),
        copy: heap_block_copy,
        dispose: heap_block_dispose,
    };

    impl HeapBlock {
        fn literal(group: usize, magic: usize, invoke: unsafe extern "C" fn(Id, Id, Id)) -> Self {
            objc::bootstrap();
            let isa = objc::class::lookup(c"__NSStackBlock__")
                .map(|c| objc::class::ptr(c) as *const c_void)
                .expect("objc::block registered the stack block class");
            Self {
                isa,
                flags: BLOCK_HAS_COPY_DISPOSE,
                reserved: 0,
                invoke,
                descriptor: &HEAP_DESCRIPTOR,
                group,
                magic,
            }
        }

        fn id(&self) -> Id {
            self as *const HeapBlock as Id
        }
    }

    /// An `NSError` domain or description as Rust text.
    ///
    /// # Safety
    ///
    /// `object` must be null or a live `NSString`.
    unsafe fn ns_text(object: Id) -> Option<String> {
        unsafe { text_of(object) }
    }

    fn error_code_and_domain(error: Id) -> (i64, String) {
        let error_class = class(c"NSError");
        // SAFETY: `NSError` is registered by `foundation::bootstrap`.
        let code: i64 = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> i64 =
                std::mem::transmute(imp(error_class, "code", true));
            f(error, objc::sel::get("code"))
        };
        let domain = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id =
                std::mem::transmute(imp(error_class, "domain", true));
            ns_text(f(error, objc::sel::get("domain")))
        }
        .unwrap_or_default();
        (code, domain)
    }

    #[test]
    fn exports_every_class_metaclass_and_error_domain() {
        let symbols = data_symbols();
        assert_eq!(symbols.len(), CLASS_NAMES.len() * 2 + 1);
        let names: HashSet<&str> = symbols.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names.len(), symbols.len(), "duplicate symbol name");
        assert!(symbols.iter().all(|(_, address)| *address != 0));
        for name in CLASS_NAMES {
            let symbol = name.to_str().expect("ASCII class name");
            assert!(names.contains(format!("_OBJC_CLASS_$_{symbol}").as_str()));
            assert!(names.contains(format!("_OBJC_METACLASS_$_{symbol}").as_str()));
        }
        assert!(names.contains("_GKErrorDomain"));
        let cell = symbols
            .iter()
            .find(|(name, _)| name == "_GKErrorDomain")
            .expect("error domain symbol")
            .1;
        // SAFETY: the cell holds an interned NSString made by this crate.
        let string = unsafe { *(cell as *const usize) as Id };
        assert_eq!(unsafe { ns_text(string) }.as_deref(), Some(ERROR_DOMAIN));
    }

    #[test]
    fn local_player_inherits_from_player_and_is_unauthenticated() {
        bootstrap();
        let local = local_player_class();
        assert!(local.chain().any(|c| std::ptr::eq(c, player_class())));
        // SAFETY: registered class and method.
        let get_local: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(imp(local, "localPlayer", false)) };
        let player =
            unsafe { get_local(objc::class::ptr(local) as Id, objc::sel::get("localPlayer")) };
        assert_eq!(player, unsafe {
            get_local(objc::class::ptr(local) as Id, objc::sel::get("localPlayer"))
        });
        let is_authenticated: unsafe extern "C" fn(Id, Sel) -> u8 =
            unsafe { std::mem::transmute(imp(local, "isAuthenticated", true)) };
        assert_eq!(
            unsafe { is_authenticated(player, objc::sel::get("isAuthenticated")) },
            NO
        );
        let player_id: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(imp(player_class(), "playerID", true)) };
        assert!(unsafe { player_id(player, objc::sel::get("playerID")) }.is_null());
    }

    static AUTH_ANSWER: Mutex<Option<mpsc::Sender<(bool, bool, i64, String)>>> = Mutex::new(None);

    unsafe extern "C" fn auth_heard(_block: Id, player: Id, error: Id) {
        let (code, domain) = error_code_and_domain(error);
        let sender = AUTH_ANSWER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(sender) = sender {
            let _ = sender.send((player.is_null(), !error.is_null(), code, domain));
        }
    }

    #[test]
    fn set_authenticate_handler_delivers_not_authenticated_error_asynchronously() {
        bootstrap();
        let local = local_player_class();
        // SAFETY: registered class and methods.
        let get_local: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(imp(local, "localPlayer", false)) };
        let set_handler: unsafe extern "C" fn(Id, Sel, Id) =
            unsafe { std::mem::transmute(imp(local, "setAuthenticateHandler:", true)) };
        let get_handler: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(imp(local, "authenticateHandler", true)) };
        let player =
            unsafe { get_local(objc::class::ptr(local) as Id, objc::sel::get("localPlayer")) };
        let (tx, rx) = mpsc::channel();
        *AUTH_ANSWER.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        // Leaked so the stored handler remains valid after this test returns.
        let block = Box::leak(Box::new(global_block(auth_heard as *const c_void)));
        unsafe {
            set_handler(
                player,
                objc::sel::get("setAuthenticateHandler:"),
                block.id(),
            )
        };
        let (nil_view, has_error, code, domain) = rx
            .recv_timeout(ANSWER_TIMEOUT)
            .expect("authenticate handler was not called");
        assert!(nil_view, "no view controller was presented");
        assert!(has_error, "no NSError was delivered");
        assert_eq!(code, GK_ERROR_NOT_AUTHENTICATED);
        assert_eq!(domain, ERROR_DOMAIN);
        assert_eq!(
            unsafe { get_handler(player, objc::sel::get("authenticateHandler")) },
            block.id()
        );
        *AUTH_ANSWER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    #[test]
    fn achievement_round_trips_identifier_and_completion() {
        bootstrap();
        let _pool = Pool::push();
        let class = achievement_class();
        // SAFETY: registered class and methods.
        let init: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            unsafe { std::mem::transmute(imp(class, "initWithIdentifier:", true)) };
        let get_id: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(imp(class, "identifier", true)) };
        let get_percent: unsafe extern "C" fn(Id, Sel) -> f64 =
            unsafe { std::mem::transmute(imp(class, "percentComplete", true)) };
        let set_percent: unsafe extern "C" fn(Id, Sel, f64) =
            unsafe { std::mem::transmute(imp(class, "setPercentComplete:", true)) };
        let completed: unsafe extern "C" fn(Id, Sel) -> u8 =
            unsafe { std::mem::transmute(imp(class, "isCompleted", true)) };
        let banner: unsafe extern "C" fn(Id, Sel) -> u8 =
            unsafe { std::mem::transmute(imp(class, "showsCompletionBanner", true)) };
        let set_banner: unsafe extern "C" fn(Id, Sel, u8) =
            unsafe { std::mem::transmute(imp(class, "setShowsCompletionBanner:", true)) };

        let name = objc::arc::autorelease(foundation::string::from_str("achievement.1"));
        // SAFETY: a freshly allocated `GKAchievement`.
        let object = objc::object::create_instance(class, 0);
        let object = unsafe { init(object, objc::sel::get("initWithIdentifier:"), name) };
        assert_eq!(
            unsafe { ns_text(get_id(object, objc::sel::get("identifier"))) }.as_deref(),
            Some("achievement.1")
        );
        assert_eq!(
            unsafe { get_percent(object, objc::sel::get("percentComplete")) },
            0.0
        );
        assert_eq!(
            unsafe { completed(object, objc::sel::get("isCompleted")) },
            NO
        );
        unsafe {
            set_percent(
                object,
                objc::sel::get("setPercentComplete:"),
                COMPLETED_PERCENT,
            )
        };
        assert_eq!(
            unsafe { get_percent(object, objc::sel::get("percentComplete")) },
            COMPLETED_PERCENT
        );
        assert_eq!(
            unsafe { completed(object, objc::sel::get("isCompleted")) },
            YES
        );
        unsafe { set_banner(object, objc::sel::get("setShowsCompletionBanner:"), YES) };
        assert_eq!(
            unsafe { banner(object, objc::sel::get("showsCompletionBanner")) },
            YES
        );
        objc::arc::release(object);
    }

    #[test]
    fn shared_dialog_controller_has_no_ui() {
        bootstrap();
        let class = dialog_controller_class();
        // SAFETY: registered class and methods.
        let shared: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(imp(class, "sharedDialogController", false)) };
        let present: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
            unsafe { std::mem::transmute(imp(class, "presentViewController:", true)) };
        let parent: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(imp(class, "parentWindow", true)) };
        let set_parent: unsafe extern "C" fn(Id, Sel, Id) =
            unsafe { std::mem::transmute(imp(class, "setParentWindow:", true)) };
        let dismiss: unsafe extern "C" fn(Id, Sel, Id) =
            unsafe { std::mem::transmute(imp(class, "dismiss:", true)) };

        let controller = unsafe {
            shared(
                objc::class::ptr(class) as Id,
                objc::sel::get("sharedDialogController"),
            )
        };
        assert_eq!(controller, unsafe {
            shared(
                objc::class::ptr(class) as Id,
                objc::sel::get("sharedDialogController"),
            )
        });
        assert_eq!(
            unsafe {
                present(
                    controller,
                    objc::sel::get("presentViewController:"),
                    std::ptr::null_mut(),
                )
            },
            NO
        );
        let window = objc::object::create_instance(super::class(c"NSObject"), 0);
        unsafe { set_parent(controller, objc::sel::get("setParentWindow:"), window) };
        {
            let _pool = Pool::push();
            assert_eq!(
                unsafe { parent(controller, objc::sel::get("parentWindow")) },
                window
            );
        }
        objc::arc::release(window);
        assert!(unsafe { parent(controller, objc::sel::get("parentWindow")) }.is_null());
        unsafe { dismiss(controller, objc::sel::get("dismiss:"), std::ptr::null_mut()) };
    }

    static RESET_ANSWER: Mutex<Option<mpsc::Sender<(i64, String)>>> = Mutex::new(None);

    unsafe extern "C" fn reset_heard(_block: Id, error: Id) {
        let sender = RESET_ANSWER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(sender) = sender {
            let _ = sender.send(error_code_and_domain(error));
        }
    }

    #[test]
    fn achievement_completions_report_not_authenticated() {
        bootstrap();
        let class = achievement_class();
        // SAFETY: registered class method.
        let reset: unsafe extern "C" fn(Id, Sel, Id) = unsafe {
            std::mem::transmute(imp(class, "resetAchievementsWithCompletionHandler:", false))
        };
        let (tx, rx) = mpsc::channel();
        *RESET_ANSWER.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let block = Box::leak(Box::new(global_block(reset_heard as *const c_void)));
        unsafe {
            reset(
                objc::class::ptr(class) as Id,
                objc::sel::get("resetAchievementsWithCompletionHandler:"),
                block.id(),
            )
        };
        let (code, domain) = rx
            .recv_timeout(ANSWER_TIMEOUT)
            .expect("reset completion was not called");
        assert_eq!(code, GK_ERROR_NOT_AUTHENTICATED);
        assert_eq!(domain, ERROR_DOMAIN);
        *RESET_ANSWER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    #[test]
    fn bool_methods_use_darwin_c_encoding() {
        bootstrap();
        for (class, name, types) in [
            (local_player_class(), "isAuthenticated", c"c16@0:8"),
            (local_player_class(), "isUnderage", c"c16@0:8"),
            (
                local_player_class(),
                "isMultiplayerGamingRestricted",
                c"c16@0:8",
            ),
            (
                local_player_class(),
                "isPersonalizedCommunicationRestricted",
                c"c16@0:8",
            ),
            (achievement_class(), "isCompleted", c"c16@0:8"),
            (achievement_class(), "showsCompletionBanner", c"c16@0:8"),
            (
                achievement_class(),
                "setShowsCompletionBanner:",
                c"v20@0:8c16",
            ),
            (
                dialog_controller_class(),
                "presentViewController:",
                c"c24@0:8@16",
            ),
        ] {
            let method = class
                .method(objc::sel::get(name))
                .unwrap_or_else(|| panic!("missing method {name}"));
            assert_eq!(
                unsafe { CStr::from_ptr(method.types()) },
                types,
                "{name} must use Darwin BOOL encoding"
            );
        }
        for name in CLASS_NAMES {
            let class = class(name);
            for method in class
                .own_methods()
                .into_iter()
                .chain(class.metaclass().own_methods())
            {
                let types = unsafe { CStr::from_ptr(method.types()) };
                assert!(
                    !types.to_bytes().contains(&b'B'),
                    "{} uses C++ BOOL encoding {types:?}",
                    name.to_str().unwrap_or("?")
                );
            }
        }
    }

    /// A weak delegate slot reads back the delegate, then reads nil once it is
    /// deallocated; a setter on an uninitialized controller is a safe no-op.
    fn weak_delegate_zeroes_on_dealloc(
        owner: &'static Class,
        getter: &str,
        setter: &str,
        call_init: bool,
    ) {
        let _pool = Pool::push();
        let get: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(imp(owner, getter, true)) };
        let set: unsafe extern "C" fn(Id, Sel, Id) =
            unsafe { std::mem::transmute(imp(owner, setter, true)) };
        let controller = objc::object::create_instance(owner, 0);
        assert!(!controller.is_null());
        if call_init {
            let init: unsafe extern "C" fn(Id, Sel) -> Id =
                unsafe { std::mem::transmute(imp(owner, "init", true)) };
            assert_eq!(
                unsafe { init(controller, objc::sel::get("init")) },
                controller
            );
        }
        {
            let _inner = Pool::push();
            assert!(unsafe { get(controller, objc::sel::get(getter)) }.is_null());
        }
        let delegate = objc::object::create_instance(class(c"NSObject"), 0);
        assert!(!delegate.is_null());
        unsafe { set(controller, objc::sel::get(setter), delegate) };
        {
            let _inner = Pool::push();
            if call_init {
                assert_eq!(unsafe { get(controller, objc::sel::get(getter)) }, delegate);
            } else {
                assert!(unsafe { get(controller, objc::sel::get(getter)) }.is_null());
            }
        }
        objc::arc::release(delegate);
        {
            let _inner = Pool::push();
            assert!(
                unsafe { get(controller, objc::sel::get(getter)) }.is_null(),
                "weak delegate must zero when the delegate deallocates"
            );
        }
        objc::arc::release(controller);
    }

    #[test]
    fn view_controller_delegates_zero_on_dealloc() {
        bootstrap();
        for (class, getter, setter) in [
            (
                game_center_view_controller_class(),
                "gameCenterDelegate",
                "setGameCenterDelegate:",
            ),
            (
                matchmaker_view_controller_class(),
                "matchmakerDelegate",
                "setMatchmakerDelegate:",
            ),
        ] {
            weak_delegate_zeroes_on_dealloc(class, getter, setter, true);
            weak_delegate_zeroes_on_dealloc(class, getter, setter, false);
        }
    }

    #[test]
    fn controller_first_setters_do_not_race() {
        bootstrap();
        for (owner, getter, setter) in [
            (
                game_center_view_controller_class(),
                "gameCenterDelegate",
                "setGameCenterDelegate:",
            ),
            (
                matchmaker_view_controller_class(),
                "matchmakerDelegate",
                "setMatchmakerDelegate:",
            ),
            (
                dialog_controller_class(),
                "parentWindow",
                "setParentWindow:",
            ),
        ] {
            let _pool = Pool::push();
            let get: unsafe extern "C" fn(Id, Sel) -> Id =
                unsafe { std::mem::transmute(imp(owner, getter, true)) };
            let set: unsafe extern "C" fn(Id, Sel, Id) =
                unsafe { std::mem::transmute(imp(owner, setter, true)) };
            let init: unsafe extern "C" fn(Id, Sel) -> Id =
                unsafe { std::mem::transmute(imp(owner, "init", true)) };
            let controller = objc::object::create_instance(owner, 0);
            assert!(!controller.is_null());
            assert_eq!(
                unsafe { init(controller, objc::sel::get("init")) },
                controller
            );
            let controller_addr = controller as usize;
            let delegates: Vec<Id> = (0..4)
                .map(|_| objc::object::create_instance(class(c"NSObject"), 0))
                .collect();
            let delegate_addrs: Vec<usize> = delegates.iter().map(|&d| d as usize).collect();
            let expected = delegate_addrs.as_slice();
            std::thread::scope(|scope| {
                for &addr in &delegate_addrs {
                    scope.spawn(move || {
                        let _inner = Pool::push();
                        unsafe {
                            set(controller_addr as Id, objc::sel::get(setter), addr as Id);
                            let seen = get(controller_addr as Id, objc::sel::get(getter));
                            assert!(
                                expected.contains(&(seen as usize)),
                                "weak slot must hold one of the live delegates"
                            );
                        }
                    });
                }
            });
            for delegate in delegates {
                objc::arc::release(delegate);
            }
            objc::arc::release(controller);
        }
    }

    static STRESS_INVOKED: AtomicUsize = AtomicUsize::new(0);
    static STRESS_BAD_ARG: AtomicUsize = AtomicUsize::new(0);
    static STRESS_GETTER_COPIES: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn stress_heard(block: Id, player: Id, error: Id) {
        if !player.is_null() || error.is_null() {
            STRESS_BAD_ARG.fetch_add(1, Ordering::SeqCst);
        }
        let magic = unsafe { (*(block as *const HeapBlock)).magic };
        if magic == 0 || magic == DEAD_MAGIC {
            HEAP_BAD_MAGIC[STRESS_GROUP].fetch_add(1, Ordering::SeqCst);
        }
        STRESS_INVOKED.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn local_player_state_drop_releases_stored_block() {
        bootstrap();
        let mut state = LocalPlayerState::default();
        let baseline_copies = HEAP_COPIES[DROP_GROUP].load(Ordering::SeqCst);
        let baseline_disposes = HEAP_DISPOSES[DROP_GROUP].load(Ordering::SeqCst);
        let literal = HeapBlock::literal(DROP_GROUP, DROP_MAGIC, stress_heard);
        let copied = darwin::call_as_darwin!(objc::block::copy(literal.id()));
        assert_eq!(
            HEAP_COPIES[DROP_GROUP].load(Ordering::SeqCst),
            baseline_copies + 1
        );
        *state.authenticate_handler.get_mut().unwrap() = copied as usize;
        drop(state);
        assert_eq!(
            HEAP_DISPOSES[DROP_GROUP].load(Ordering::SeqCst),
            baseline_disposes + 1
        );
        assert_eq!(HEAP_LIVE[DROP_GROUP].load(Ordering::SeqCst), 0);
        assert_eq!(HEAP_BAD_MAGIC[DROP_GROUP].load(Ordering::SeqCst), 0);
    }

    #[test]
    fn set_authenticate_handler_survives_concurrent_replacement_and_reads() {
        bootstrap();
        let local = local_player_class();
        let set_handler: unsafe extern "C" fn(Id, Sel, Id) =
            unsafe { std::mem::transmute(imp(local, "setAuthenticateHandler:", true)) };
        let get_handler: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(imp(local, "authenticateHandler", true)) };
        // A private instance keeps this stress test isolated from the singleton.
        let player = foundation::boxed::make(local, LocalPlayerState::default());
        assert!(!player.is_null());
        let player_addr = player as usize;
        let threads = 4;
        let iterations = 150;
        let total = threads * iterations;
        let baseline_copies = HEAP_COPIES[STRESS_GROUP].load(Ordering::SeqCst);
        let baseline_disposes = HEAP_DISPOSES[STRESS_GROUP].load(Ordering::SeqCst);
        let baseline_invoked = STRESS_INVOKED.load(Ordering::SeqCst);
        let baseline_getter = STRESS_GETTER_COPIES.load(Ordering::SeqCst);

        std::thread::scope(|scope| {
            for t in 0..threads {
                scope.spawn(move || {
                    for i in 0..iterations {
                        let _pool = Pool::push();
                        let magic = t * iterations + i + 1;
                        let literal = HeapBlock::literal(STRESS_GROUP, magic, stress_heard);
                        unsafe {
                            set_handler(
                                player_addr as Id,
                                objc::sel::get("setAuthenticateHandler:"),
                                literal.id(),
                            );
                            let returned = get_handler(
                                player_addr as Id,
                                objc::sel::get("authenticateHandler"),
                            );
                            if !returned.is_null() {
                                STRESS_GETTER_COPIES.fetch_add(1, Ordering::SeqCst);
                                let seen = (*(returned as *const HeapBlock)).magic;
                                assert!(
                                    seen != DEAD_MAGIC && (1..=total).contains(&seen),
                                    "getter returned a freed or foreign block: {seen}"
                                );
                            }
                        }
                    }
                });
            }
        });
        {
            let _pool = Pool::push();
            unsafe {
                set_handler(
                    player_addr as Id,
                    objc::sel::get("setAuthenticateHandler:"),
                    std::ptr::null_mut(),
                )
            };
        }
        let deadline = std::time::Instant::now() + ANSWER_TIMEOUT;
        while (STRESS_INVOKED.load(Ordering::SeqCst) < baseline_invoked + total
            || HEAP_LIVE[STRESS_GROUP].load(Ordering::SeqCst) != 0)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            STRESS_INVOKED.load(Ordering::SeqCst) - baseline_invoked,
            total,
            "every dispatched handler must run"
        );
        assert_eq!(STRESS_BAD_ARG.load(Ordering::SeqCst), 0);
        assert_eq!(HEAP_BAD_MAGIC[STRESS_GROUP].load(Ordering::SeqCst), 0);
        assert_eq!(HEAP_LIVE[STRESS_GROUP].load(Ordering::SeqCst), 0);
        let getter_copies = STRESS_GETTER_COPIES.load(Ordering::SeqCst) - baseline_getter;
        assert!(
            getter_copies > 0,
            "getter returned live blocks under stress"
        );
        // Copying an already-heap block in the getter retains it without running
        // `copy_helper` again; each setter call promotes two stack copies.
        let expected = 2 * total;
        assert_eq!(
            HEAP_COPIES[STRESS_GROUP].load(Ordering::SeqCst) - baseline_copies,
            expected,
            "each set creates a stored and a dispatched heap copy"
        );
        assert_eq!(
            HEAP_DISPOSES[STRESS_GROUP].load(Ordering::SeqCst) - baseline_disposes,
            expected,
            "every heap copy must be disposed exactly once"
        );
        objc::arc::release(player);
    }
}
