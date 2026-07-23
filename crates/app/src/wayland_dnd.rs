//! Native-Wayland file drag-and-drop bridge (feature `wayland_dnd`, Linux only).
//!
//! Cross-platform drop acquisition (see [`crate::platform`]):
//! - **macOS / Windows / Linux X11**: winit delivers drops → Bevy `FileDragAndDrop`.
//! - **Linux Wayland**: winit 0.30 has **no** Wayland DnD (official: unsupported).
//!   This module talks `wl_data_device` on winit's live display and re-injects the
//!   same [`FileDragAndDrop`] messages so [`crate::csv_load`] stays SSOT.
//!
//! # How it shares winit's connection
//!
//! Wayland drag-and-drop is scoped to the client connection that owns the surface being
//! dragged over, so a fresh connection would never see drops on winit's window. Instead we
//! wrap winit's live `wl_display` (obtained via [`RawHandleWrapper::get_display_handle`])
//! with [`Backend::from_foreign_display`] and open a **second event queue on the same
//! connection**. When winit (or our optional self-read) reads the socket, libwayland
//! routes events for *our* proxies into *our* queue; we drain it with
//! [`EventQueue::dispatch_pending`] from a main-thread Bevy system. Self-read is
//! prepare_read → poll(fd, 0) → read only if ready (never disconnects the display).
//!
//! # Status: prototype
//!
//! Proven to compile and to bind the data-device at startup; the actual drop transfer can
//! only be exercised by a real drag from a file manager (it cannot be scripted headlessly).
//! Known rough edges: the drop payload is read with a bounded blocking poll on the main
//! thread (fine for the tiny `text/uri-list`, but a stall if a compositor misbehaves), and
//! cursor-position semantics during the drag are ignored (we only care about the file).

use std::os::fd::AsFd;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::Mutex;

use bevy::prelude::*;
use bevy::window::{FileDragAndDrop, PrimaryWindow, RawHandleWrapper};
use raw_window_handle::RawDisplayHandle;
use wayland_backend::sys::client::Backend;
use wayland_client::{
    event_created_child,
    protocol::{
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::{DndAction, WlDataDeviceManager},
        wl_data_offer::{self, WlDataOffer},
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};

/// Canonical drop MIME: a newline-separated list of `file://` URIs. Parameterized
/// variants of it are accepted too — see [`pick_uri_list_mime`].
const URI_LIST: &str = "text/uri-list";

/// Whether `HBT_WAYLAND_DND_DEBUG` is set — gates the per-event `[wl-dnd]` trace used to
/// diagnose which stage of a drop fails (enter / mimes / accept / drop / receive / parse).
fn debug_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("HBT_WAYLAND_DND_DEBUG").is_some_and(|v| !v.is_empty()))
}

macro_rules! trace_dnd {
    ($($arg:tt)*) => {
        if debug_enabled() {
            eprintln!("[wl-dnd] {}", format_args!($($arg)*));
        }
    };
}

/// Whether to pull events off the socket ourselves each frame.
///
/// Default **on**: during a drag from a file manager the Bevy window is often unfocused, and
/// winit may not pump our secondary queue while focus is elsewhere. Set
/// `HBT_WAYLAND_DND_SELFREAD=0` to disable if a compositor races badly with winit's reader.
fn self_read_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("HBT_WAYLAND_DND_SELFREAD") {
        // Explicit off.
        Ok(v) if matches!(v.as_str(), "0" | "false" | "off" | "no") => false,
        // Explicit on (any other non-empty value).
        Ok(v) if !v.is_empty() => true,
        // Default: on — drop-from-file-manager needs it.
        _ => true,
    })
}

/// Installs the experimental native-Wayland drag-and-drop listener. Self-gates at runtime:
/// on an X11/XWayland display the foreign-display handle is not Wayland, so it never
/// initializes and costs nothing.
pub struct WaylandDndPlugin;

impl Plugin for WaylandDndPlugin {
    fn build(&self, app: &mut App) {
        // PreUpdate so DroppedFile/HoveredFile land before csv_load's Update consumers.
        app.init_non_send_resource::<WaylandDndListener>()
            .add_systems(PreUpdate, drive_wayland_dnd);
    }
}

/// Lazily-initialized listener. Retries only while the window handle is missing;
/// once the display is known to be non-Wayland, stays [`ListenerSlot::Unavailable`].
#[derive(Default)]
struct WaylandDndListener(ListenerSlot);

#[derive(Default)]
enum ListenerSlot {
    #[default]
    Pending,
    /// Boxed so the `Pending`/`Unavailable` slots stay small (clippy large_enum_variant).
    Active(Box<Listener>),
    /// X11/XWayland or missing display forever — do not re-probe every frame.
    Unavailable,
}

struct Listener {
    conn: Connection,
    queue: EventQueue<DndState>,
    state: DndState,
}

/// Wayland-side state, mutated from `dispatch_pending` callbacks on the main thread.
#[derive(Default)]
struct DndState {
    seat: Option<WlSeat>,
    manager: Option<WlDataDeviceManager>,
    data_device: Option<WlDataDevice>,
    /// The offer for the in-flight drag (set on `enter`, destroyed+cleared on leave/drop).
    offer: Option<WlDataOffer>,
    /// Serial from the last `enter`, needed to re-`accept` on motion (accept has no serial
    /// of its own; it references the enter that started the drag).
    enter_serial: u32,
    /// Whether the compositor delivered a usable `wl_data_offer.action` for the drag in
    /// flight. `finish` without it is a protocol error — fatal on the shared connection.
    action_negotiated: bool,
    /// File paths extracted on `drop`, drained into [`FileDragAndDrop`] by [`drive_wayland_dnd`].
    dropped: Vec<PathBuf>,
    /// Pending hover affordance: `Some(true)` = enter, `Some(false)` = leave/cancel.
    /// Path is unknown until drop on Wayland, so hover uses an empty path_buf.
    hover: Option<bool>,
    /// One-shot "listener active" log guard.
    active_logged: bool,
    /// Debug heartbeat: counts `drive_wayland_dnd` runs so the trace shows whether the
    /// system keeps ticking during a drag (scheduling) vs. ticking-but-empty (routing).
    tick: u64,
}

/// Per-offer user data: the MIME types the source advertises, filled by `wl_data_offer.offer`
/// events before the `enter`/`drop` that reference the offer.
#[derive(Default)]
struct OfferMimes(Mutex<Vec<String>>);

impl OfferMimes {
    fn snapshot(&self) -> Vec<String> {
        self.0.lock().map(|mimes| mimes.clone()).unwrap_or_default()
    }
}

/// Runs every frame: initializes the listener once the window handle exists, drains any
/// Wayland events winit routed into our queue, and forwards completed drops as Bevy messages.
fn drive_wayland_dnd(
    mut listener: NonSendMut<WaylandDndListener>,
    handles: Query<&RawHandleWrapper, With<PrimaryWindow>>,
    windows: Query<Entity, With<PrimaryWindow>>,
    mut drops: MessageWriter<FileDragAndDrop>,
) {
    match &listener.0 {
        ListenerSlot::Unavailable => return,
        ListenerSlot::Pending => match try_init(&handles) {
            InitOutcome::NotReady => return,
            InitOutcome::NotWayland => {
                listener.0 = ListenerSlot::Unavailable;
                return;
            }
            InitOutcome::Ready(l) => listener.0 = ListenerSlot::Active(l),
        },
        ListenerSlot::Active(_) => {}
    }

    let ListenerSlot::Active(l) = &mut listener.0 else {
        return;
    };

    // Process events libwayland already queued for us (winit read the socket).
    let Listener { conn, queue, state } = l.as_mut();
    state.tick += 1;
    if state.tick % 60 == 0 {
        trace_dnd!(
            "heartbeat tick={} (system running; data_device={})",
            state.tick,
            state.data_device.is_some()
        );
    }
    match queue.dispatch_pending(state) {
        Ok(n) if n > 0 => trace_dnd!("dispatched {n} wayland event(s) this frame"),
        Ok(_) => {}
        Err(err) => {
            trace_dnd!("dispatch_pending error: {err}");
            return;
        }
    }
    // Push our own buffered requests (registry bind, accept, receive) to the compositor.
    let _ = conn.flush();

    // If winit isn't pumping our queue (e.g. window unfocused mid-drag), read the socket
    // ourselves. Official wayland-client pattern: prepare_read → poll fd (timeout 0) →
    // only then read; dropping the guard cancels a prepared read when the fd is idle.
    // Calling `read()` without polling can block the Bevy main thread (Codex P1 / libwayland).
    if self_read_enabled() {
        try_self_read_socket(conn, queue, state);
    }

    // One-shot confirmation; startup status line is owned by `platform` (SSOT).
    if state.data_device.is_some() && !state.active_logged {
        state.active_logged = true;
        info!("native-Wayland drag-and-drop listener active (wl_data_device path)");
    }

    match windows.single() {
        Ok(window) => {
            if let Some(hovering) = state.hover.take() {
                if hovering {
                    // Path unknown until Drop — empty path is enough for DropHover affordance.
                    drops.write(FileDragAndDrop::HoveredFile {
                        window,
                        path_buf: PathBuf::new(),
                    });
                } else {
                    drops.write(FileDragAndDrop::HoveredFileCanceled { window });
                }
            }
            for path_buf in state.dropped.drain(..) {
                drops.write(FileDragAndDrop::DroppedFile { window, path_buf });
            }
        }
        // No window to attribute the drop to (shutting down): discard rather than leak.
        Err(_) => {
            state.dropped.clear();
            state.hover = None;
        }
    }
}

enum InitOutcome {
    /// Primary window / raw handle not ready yet — retry next frame.
    NotReady,
    /// Display is not Wayland (X11/XWayland) — stop probing.
    NotWayland,
    Ready(Box<Listener>),
}

/// Wrap winit's `wl_display` and open our data-device on a fresh queue.
fn try_init(handles: &Query<&RawHandleWrapper, With<PrimaryWindow>>) -> InitOutcome {
    let Some(wrapper) = handles.iter().next() else {
        return InitOutcome::NotReady;
    };
    let RawDisplayHandle::Wayland(display) = wrapper.get_display_handle() else {
        return InitOutcome::NotWayland;
    };

    // SAFETY: `display.display` is winit's live `wl_display`, valid for the whole app run;
    // `from_foreign_display` borrows it without taking ownership, and we never disconnect it.
    let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
    let conn = Connection::from_backend(backend);
    let queue = conn.new_event_queue::<DndState>();
    let qh = queue.handle();

    // Kick off global discovery; `seat` + `wl_data_device_manager` bind as the registry
    // events arrive over the next frames, and the data-device is created then (see below).
    let _registry = conn.display().get_registry(&qh, ());
    let _ = conn.flush();

    InitOutcome::Ready(Box::new(Listener {
        conn,
        queue,
        state: DndState::default(),
    }))
}

impl Dispatch<WlRegistry, ()> for DndState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_seat" if state.seat.is_none() => {
                let v = version.min(5);
                trace_dnd!("bind wl_seat v{v} (advertised v{version})");
                state.seat = Some(registry.bind::<WlSeat, _, _>(name, v, qh, ()));
            }
            "wl_data_device_manager" if state.manager.is_none() => {
                let v = version.min(3);
                trace_dnd!("bind wl_data_device_manager v{v} (advertised v{version})");
                state.manager = Some(registry.bind::<WlDataDeviceManager, _, _>(name, v, qh, ()));
            }
            _ => return,
        }
        // Once both globals exist, create the per-seat data-device that carries drop events.
        if state.data_device.is_none() {
            if let (Some(seat), Some(manager)) = (state.seat.clone(), state.manager.clone()) {
                trace_dnd!("creating wl_data_device (manager v{})", manager.version());
                state.data_device = Some(manager.get_data_device(&seat, qh, ()));
            }
        }
    }
}

// The seat and manager proxies live on our queue but carry no events we care about.
impl Dispatch<WlSeat, ()> for DndState {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlDataDeviceManager, ()> for DndState {
    fn event(
        _: &mut Self,
        _: &WlDataDeviceManager,
        _: <WlDataDeviceManager as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlDataDevice, ()> for DndState {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            // Introduces the offer for an upcoming `enter` (drag) or `selection`
            // (clipboard). Not stored: `enter` carries the drag offer itself, and caching
            // here would let a clipboard offer clobber an in-flight drag's offer.
            wl_data_device::Event::DataOffer { id } => {
                trace_dnd!("data_offer (new offer v{})", id.version());
            }
            // Drag entered our surface: accept `text/uri-list` so the compositor allows a drop.
            wl_data_device::Event::Enter {
                serial,
                id: Some(offer),
                ..
            } => {
                let mimes = offer
                    .data::<OfferMimes>()
                    .map(OfferMimes::snapshot)
                    .unwrap_or_default();
                // Some portals advertise `text/uri-list` with charset params; accept any
                // URI-list variant so Nautilus/Dolphin drops land.
                let accepted_mime = pick_uri_list_mime(&mimes);
                let wants = accepted_mime.is_some();
                trace_dnd!(
                    "ENTER serial={serial} offer_v={} uri_list={wants} mimes={mimes:?}",
                    offer.version()
                );
                if let Some(mime) = accepted_mime {
                    offer.accept(serial, Some(mime.to_string()));
                    // `set_actions`/`finish` need wl_data_offer v3; older compositors would
                    // treat the call as a protocol error (fatal on the shared connection).
                    if offer.version() >= 3 {
                        offer.set_actions(DndAction::Copy, DndAction::Copy);
                    }
                    state.hover = Some(true);
                } else {
                    offer.accept(serial, None);
                }
                state.enter_serial = serial;
                state.action_negotiated = false;
                state.offer = Some(offer);
                // Flush now: the compositor must see our `accept` while the pointer is still
                // over the window, or it shows the "no-drop" cursor and never sends `drop`.
                let _ = conn.flush();
            }
            // Re-affirm acceptance as the pointer moves, like GTK/Qt do, so the compositor
            // keeps the drop enabled for the whole hover (some compositors re-evaluate here).
            wl_data_device::Event::Motion { .. } => {
                if let Some(offer) = state.offer.clone() {
                    let mimes = offer
                        .data::<OfferMimes>()
                        .map(OfferMimes::snapshot)
                        .unwrap_or_default();
                    if let Some(mime) = pick_uri_list_mime(&mimes) {
                        offer.accept(state.enter_serial, Some(mime.to_string()));
                        if offer.version() >= 3 {
                            offer.set_actions(DndAction::Copy, DndAction::Copy);
                        }
                        let _ = conn.flush();
                    }
                }
            }
            wl_data_device::Event::Leave => {
                trace_dnd!("LEAVE (drag left window / cancelled)");
                // Spec: "The client must destroy the wl_data_offer introduced at enter time."
                if let Some(offer) = state.offer.take() {
                    offer.destroy();
                }
                state.hover = Some(false);
            }
            wl_data_device::Event::Drop => {
                if let Some(offer) = state.offer.take() {
                    let mimes = offer
                        .data::<OfferMimes>()
                        .map(OfferMimes::snapshot)
                        .unwrap_or_default();
                    match pick_uri_list_mime(&mimes) {
                        Some(mime) => {
                            trace_dnd!("DROP → receiving {mime}");
                            match receive_uri_list(conn, &offer, mime) {
                                Some(text) => {
                                    let paths = parse_uri_list(&text);
                                    trace_dnd!(
                                        "received {} byte(s), parsed {} path(s): {paths:?}",
                                        text.len(),
                                        paths.len()
                                    );
                                    state.dropped.extend(paths);
                                }
                                None => trace_dnd!("DROP receive failed (empty/timeout/non-utf8)"),
                            }
                            // `finish` is only legal after a non-NULL `accept` *and* a
                            // received `wl_data_offer.action`; violating either is a
                            // protocol error, fatal for the whole shared winit connection.
                            if offer.version() >= 3 && state.action_negotiated {
                                offer.finish();
                            }
                        }
                        // We accepted NULL at enter (nothing usable advertised), yet the
                        // compositor dropped anyway: nothing to receive, `finish` illegal.
                        None => trace_dnd!("DROP without accepted mime; mimes={mimes:?}"),
                    }
                    // Drop ends the hover (csv_load clears DropHover on DroppedFile too).
                    state.hover = Some(false);
                    offer.destroy();
                } else {
                    trace_dnd!("DROP with no active offer (missed enter?)");
                }
            }
            // Clipboard selection, not drag-and-drop: release it.
            wl_data_device::Event::Selection { id: Some(offer) } => {
                offer.destroy();
            }
            _ => {}
        }
    }

    event_created_child!(DndState, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, OfferMimes::default()),
    ]);
}

impl Dispatch<WlDataOffer, OfferMimes> for DndState {
    fn event(
        state: &mut Self,
        _: &WlDataOffer,
        event: wl_data_offer::Event,
        data: &OfferMimes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_offer::Event::Offer { mime_type } => {
                trace_dnd!("offer advertises mime: {mime_type}");
                if let Ok(mut mimes) = data.0.lock() {
                    mimes.push(mime_type);
                }
            }
            // Dnd-action negotiation result (drag offers only); prerequisite for `finish`.
            wl_data_offer::Event::Action { dnd_action } => {
                let negotiated = dnd_action
                    .into_result()
                    .is_ok_and(|action| !action.is_empty());
                trace_dnd!("offer action negotiated: {dnd_action:?} (usable={negotiated})");
                state.action_negotiated = negotiated;
            }
            _ => {}
        }
    }
}

/// Choose the advertised mime we `accept`/`receive`, echoing the source's exact spelling
/// (sources match the accepted string verbatim). Prefer plain `text/uri-list`, then any
/// parameterized variant some portals advertise (e.g. `text/uri-list;charset=utf-8`).
///
/// `text/x-moz-url` is deliberately rejected: its payload is UTF-16, which
/// [`parse_uri_list`] (UTF-8, `file://`-only) can never extract a path from, so accepting
/// it would advertise a drop the viewer then silently ignores.
fn pick_uri_list_mime(mimes: &[String]) -> Option<&str> {
    fn is_uri_list_variant(mime: &str) -> bool {
        let bytes = mime.as_bytes();
        bytes.len() > URI_LIST.len()
            && bytes[..URI_LIST.len()].eq_ignore_ascii_case(URI_LIST.as_bytes())
            && bytes[URI_LIST.len()] == b';'
    }
    mimes
        .iter()
        .find(|m| m.eq_ignore_ascii_case(URI_LIST))
        .or_else(|| mimes.iter().find(|m| is_uri_list_variant(m)))
        .map(String::as_str)
}

/// Whether a zero-timeout poll result means the Wayland socket is ready for
/// [`ReadEventsGuard::read`]. Pure so headless tests can lock the P1 contract without
/// a compositor: only call `read()` when the poll reports readiness interest.
fn socket_ready_for_self_read(nready: usize, revents: rustix::event::PollFlags) -> bool {
    use rustix::event::PollFlags;
    nready > 0 && revents.intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP)
}

/// Non-blocking self-read of the Wayland socket (Codex P1).
///
/// Matches the wayland-client `blocking_read` helper shape, but uses a **zero** poll
/// timeout so idle frames never stall Bevy. Guard drop cancels prepare_read when not ready.
fn try_self_read_socket(conn: &Connection, queue: &mut EventQueue<DndState>, state: &mut DndState) {
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    use rustix::io::Errno;

    let Some(guard) = conn.prepare_read() else {
        return;
    };
    let fd = guard.connection_fd();
    let mut fds = [PollFd::new(&fd, PollFlags::IN | PollFlags::ERR)];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    match poll(&mut fds, Some(&zero)) {
        // Not ready: drop guard → cancel prepared read (do not call read()).
        Ok(n) if !socket_ready_for_self_read(n, fds[0].revents()) => {}
        Ok(_) => match guard.read() {
            Ok(_) => match queue.dispatch_pending(state) {
                Ok(n) if n > 0 => trace_dnd!("self-read dispatched {n} event(s)"),
                _ => {}
            },
            // WouldBlock / other: nothing to do this frame.
            Err(err) => trace_dnd!("self-read: {err}"),
        },
        Err(Errno::INTR) => {}
        Err(err) => trace_dnd!("self-read poll: {err}"),
    }
}

/// Overall wall-clock budget for a single drop payload transfer (tiny `text/uri-list`).
const RECEIVE_DEADLINE: std::time::Duration = std::time::Duration::from_millis(1000);

/// Ask the compositor for the drop payload and read it off the transfer pipe.
///
/// Drains until **EOF** or the overall [`RECEIVE_DEADLINE`] (Codex P2). Empty / invalid
/// payloads become `None` (not `Some("")`) so the drop path never pretends it received text.
fn receive_uri_list(conn: &Connection, offer: &WlDataOffer, mime: &str) -> Option<String> {
    use rustix::pipe::{pipe_with, PipeFlags};
    use std::time::Instant;

    let (reader, writer) = pipe_with(PipeFlags::CLOEXEC).ok()?;
    offer.receive(mime.to_string(), writer.as_fd());
    drop(writer); // our copy of the write end; the compositor keeps its own and closes on finish
    conn.flush().ok()?; // deliver the `receive` request before we wait on the pipe

    let buf = drain_fd_until_eof(&reader, Instant::now() + RECEIVE_DEADLINE);
    decode_uri_list_payload(buf)
}

/// Drain a transfer pipe until the writer closes (EOF) or `deadline` is hit.
///
/// Headless-testable SSOT for multi-chunk `text/uri-list` receives: gaps between chunks
/// only consume wall time against the overall deadline, never a post-chunk quiet window.
fn drain_fd_until_eof(reader: &impl AsFd, deadline: std::time::Instant) -> Vec<u8> {
    use rustix::event::{poll, PollFd, PollFlags};
    use rustix::io::{read, Errno};
    use std::time::Instant;

    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break; // overall budget exhausted — return partial bytes if any
        }
        let timeout = duration_to_timespec(remaining);
        let mut fds = [PollFd::new(reader, PollFlags::IN | PollFlags::HUP)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => break, // no more data before deadline
            Ok(_) if !fds[0].revents().intersects(PollFlags::IN | PollFlags::HUP) => break,
            Ok(_) => match read(reader, &mut chunk) {
                Ok(0) => break, // EOF: source closed the write end — transfer complete
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(Errno::INTR) | Err(Errno::AGAIN) => continue,
                Err(_) => break,
            },
            Err(Errno::INTR) => continue,
            Err(_) => break,
        }
    }
    buf
}

/// Turn raw pipe bytes into URI-list text. Empty buffer or invalid UTF-8 → `None`
/// (never `Some("")`, which would look like a successful empty transfer).
fn decode_uri_list_payload(buf: Vec<u8>) -> Option<String> {
    if buf.is_empty() {
        return None;
    }
    String::from_utf8(buf).ok().filter(|s| !s.is_empty())
}

fn duration_to_timespec(d: std::time::Duration) -> rustix::event::Timespec {
    rustix::event::Timespec {
        tv_sec: d.as_secs() as i64,
        // Clamp subsec nanos to i64 (always fine for Duration).
        tv_nsec: i64::from(d.subsec_nanos()),
    }
}

/// Parse a `text/uri-list` body into local file paths, ignoring comments/blank lines and
/// non-`file://` URIs. Percent-decoding is byte-wise so non-UTF-8 paths survive.
fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(file_uri_to_path)
        .collect()
}

/// Strip a case-insensitive `file://` scheme (RFC 3986 schemes are case-insensitive).
fn strip_file_scheme(uri: &str) -> Option<&str> {
    const PREFIX: &[u8] = b"file://";
    let bytes = uri.as_bytes();
    if bytes.len() >= PREFIX.len() && bytes[..PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
        // Safe: PREFIX is ASCII, so the split is on a char boundary.
        Some(&uri[PREFIX.len()..])
    } else {
        None
    }
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let after_scheme = strip_file_scheme(uri)?;
    // `file:///path` → authority empty; `file://host/path` → skip the authority.
    let path_start = after_scheme.find('/')?;
    let decoded = percent_decode(&after_scheme[path_start..]);
    Some(PathBuf::from(std::ffi::OsString::from_vec(decoded)))
}

fn percent_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_uris_and_ignores_comments() {
        let body = "#comment\r\nfile:///home/u/a.csv\r\nfile:///tmp/b%20c.json\r\n\r\nhttp://x/y\n";
        let paths = parse_uri_list(body);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/home/u/a.csv"),
                PathBuf::from("/tmp/b c.json"), // %20 → space
            ]
        );
    }

    #[test]
    fn skips_authority_and_decodes_bytes() {
        assert_eq!(
            file_uri_to_path("file://localhost/data/x%2Dy.eqdsk"),
            Some(PathBuf::from("/data/x-y.eqdsk"))
        );
        assert_eq!(file_uri_to_path("/not/a/uri"), None);
        assert_eq!(file_uri_to_path("file://"), None);
    }

    #[test]
    fn file_uri_scheme_is_case_insensitive() {
        // RFC 3986: schemes are case-insensitive. Codex P2 — mixed-case producers
        // must not silently drop.
        assert_eq!(
            file_uri_to_path("File:///home/u/a.json"),
            Some(PathBuf::from("/home/u/a.json"))
        );
        assert_eq!(
            file_uri_to_path("FILE://localhost/tmp/b%20c.csv"),
            Some(PathBuf::from("/tmp/b c.csv"))
        );
        assert_eq!(
            parse_uri_list("File:///a.json\nfile:///b.json\n"),
            vec![PathBuf::from("/a.json"), PathBuf::from("/b.json")]
        );
    }

    #[test]
    fn duration_to_timespec_preserves_secs_and_nanos() {
        let d = std::time::Duration::from_millis(1250);
        let ts = duration_to_timespec(d);
        assert_eq!(ts.tv_sec, 1);
        assert_eq!(ts.tv_nsec, 250_000_000);
        let zero = duration_to_timespec(std::time::Duration::ZERO);
        assert_eq!(zero.tv_sec, 0);
        assert_eq!(zero.tv_nsec, 0);
    }

    #[test]
    fn socket_ready_for_self_read_only_when_poll_reports_interest() {
        use rustix::event::PollFlags;
        // Codex P1 contract, headless: never call read() on idle (nready==0).
        assert!(!socket_ready_for_self_read(0, PollFlags::IN));
        assert!(!socket_ready_for_self_read(1, PollFlags::empty()));
        assert!(socket_ready_for_self_read(1, PollFlags::IN));
        assert!(socket_ready_for_self_read(1, PollFlags::ERR));
        assert!(socket_ready_for_self_read(1, PollFlags::HUP));
    }

    #[test]
    fn decode_uri_list_payload_rejects_empty() {
        // Residual: empty transfer must be None, not Some("").
        assert_eq!(decode_uri_list_payload(Vec::new()), None);
        assert_eq!(decode_uri_list_payload(b"".to_vec()), None);
        assert_eq!(
            decode_uri_list_payload(b"file:///a.json\n".to_vec()).as_deref(),
            Some("file:///a.json\n")
        );
        // Invalid UTF-8 → None.
        assert_eq!(decode_uri_list_payload(vec![0xff, 0xfe]), None);
    }

    #[test]
    fn drain_pipe_survives_multi_chunk_gap_until_eof() {
        // Headless multi-chunk E2E for the receive path: a 300ms gap between chunks
        // exceeds the old 200ms "quiet period" that truncated transfers; with wall-clock
        // deadline + drain-until-EOF both chunks must arrive.
        use rustix::io::write;
        use rustix::pipe::{pipe_with, PipeFlags};
        use std::os::fd::AsFd;
        use std::thread;
        use std::time::{Duration, Instant};

        let (reader, writer) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
        let writer_thread = thread::spawn(move || {
            write(&writer, b"file:///a.json\n").expect("chunk1");
            thread::sleep(Duration::from_millis(300));
            write(&writer, b"file:///b.json\n").expect("chunk2");
            // Drop writer → EOF for the reader.
            drop(writer);
        });

        let buf = drain_fd_until_eof(
            &reader.as_fd(),
            Instant::now() + Duration::from_millis(1000),
        );
        writer_thread.join().expect("writer");
        let text = decode_uri_list_payload(buf).expect("non-empty uri-list");
        assert_eq!(
            parse_uri_list(&text),
            vec![PathBuf::from("/a.json"), PathBuf::from("/b.json")]
        );
    }

    #[test]
    fn drain_pipe_idle_deadline_returns_empty_decoded_as_none() {
        // No data and no EOF within the deadline → empty buffer → None (not Some("")).
        use rustix::pipe::{pipe_with, PipeFlags};
        use std::thread;
        use std::time::{Duration, Instant};

        let (reader, writer) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
        // Keep write end open so the reader does not see EOF; write nothing.
        let hold = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            drop(writer);
        });
        let buf = drain_fd_until_eof(&reader, Instant::now() + Duration::from_millis(50));
        assert!(buf.is_empty(), "idle pipe must not invent bytes");
        assert_eq!(decode_uri_list_payload(buf), None);
        let _ = hold.join();
    }

    #[test]
    fn drain_pipe_partial_before_deadline_without_eof() {
        // First chunk arrives, writer stays open past deadline: we keep the partial
        // payload (finish path still needs non-empty text) and still exit without hanging.
        use rustix::io::write;
        use rustix::pipe::{pipe_with, PipeFlags};
        use std::thread;
        use std::time::{Duration, Instant};

        let (reader, writer) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
        write(&writer, b"file:///partial.json\n").expect("partial");
        let hold = thread::spawn(move || {
            thread::sleep(Duration::from_millis(400));
            drop(writer);
        });
        let buf = drain_fd_until_eof(&reader, Instant::now() + Duration::from_millis(100));
        let text = decode_uri_list_payload(buf).expect("first chunk must be kept");
        assert_eq!(parse_uri_list(&text), vec![PathBuf::from("/partial.json")]);
        let _ = hold.join();
    }

    #[test]
    fn pick_uri_list_mime_prefers_plain_uri_list() {
        let mimes = vec![
            "text/plain".into(),
            "text/uri-list;charset=utf-8".into(),
            "text/uri-list".into(),
        ];
        assert_eq!(pick_uri_list_mime(&mimes), Some("text/uri-list"));
        assert_eq!(
            pick_uri_list_mime(&["application/octet-stream".into()]),
            None
        );
    }

    #[test]
    fn pick_uri_list_mime_echoes_the_advertised_spelling() {
        // Sources compare the accepted string verbatim; echo their case, not ours.
        assert_eq!(
            pick_uri_list_mime(&["Text/URI-List".into()]),
            Some("Text/URI-List")
        );
        assert_eq!(
            pick_uri_list_mime(&["text/URI-list;charset=utf-8".into()]),
            Some("text/URI-list;charset=utf-8")
        );
    }

    #[test]
    fn pick_uri_list_mime_rejects_utf16_moz_url() {
        // text/x-moz-url bodies are UTF-16: parse_uri_list can never yield a path, so
        // accepting it would show a droppable cursor for a drop that goes nowhere.
        assert_eq!(pick_uri_list_mime(&["text/x-moz-url".into()]), None);
    }
}
