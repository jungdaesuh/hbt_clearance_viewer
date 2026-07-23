//! Cross-platform native platform fixups that must run **before** the winit event loop.
//!
//! # File drag-and-drop matrix (winit 0.30 / Bevy 0.18)
//!
//! | Platform            | Drop source                                              | Status |
//! |---------------------|----------------------------------------------------------|--------|
//! | **macOS**           | winit `NSDraggingDestination` → `FileDragAndDrop`        | Native |
//! | **Windows**         | winit OLE `IDropTarget` (on by default) → same           | Native |
//! | **Linux X11**       | winit XDND → same                                        | Native |
//! | **Linux Wayland**   | winit has **no** Wayland DnD (official docs: unsupported)| Bridged by the `wayland_dnd` module when that feature is on |
//! | **Web**             | not this module; use Load design / `L` (rfd)             | N/A    |
//!
//! All native backends feed the same Bevy message [`bevy::window::FileDragAndDrop`],
//! which [`crate::csv_load`] consumes. Acquisition differs; the load pipeline is SSOT.
//!
//! # Linux-only env policy
//!
//! On Wayland, prefer the native `wayland_dnd` bridge (stable GPU path). Optionally
//! set `HBT_FORCE_X11=1` to force winit onto XWayland so **winit's** XDND path is used
//! instead — useful if a compositor breaks the experimental listener, but can be
//! unstable on some NVIDIA proprietary stacks.
//!
//! This runs at the top of `main`, before [`crate::build_app`] builds the event loop.

/// Apply pre-event-loop platform fixups and print one drag-drop backend status line.
///
/// Linux may rewrite display env for XWayland opt-in; macOS and Windows only report
/// status (their winit backends already deliver drops).
pub fn prepare_native_platform() {
    eprintln!("{}", prepare_and_status_message());
}

/// Decide, apply Linux env mutations if needed, and return the status line for this run.
///
/// Decision is made **before** any env mutation so the message matches the chosen path
/// (e.g. ForceX11 still reports XWayland after `WAYLAND_*` is cleared).
pub fn prepare_and_status_message() -> String {
    #[cfg(target_os = "linux")]
    {
        linux::prepare_and_status()
    }
    #[cfg(not(target_os = "linux"))]
    {
        drag_drop_status_message()
    }
}

/// Human-readable drag-drop backend status for this build + runtime environment
/// **without** mutating the environment.
///
/// Pure over compile-time cfg and (on Linux) process env, so tests can assert the
/// message without spawning a window.
pub fn drag_drop_status_message() -> String {
    #[cfg(target_os = "macos")]
    {
        "hbt-clearance-viewer: drag-and-drop — macOS (winit NSDraggingDestination)".to_string()
    }
    #[cfg(target_os = "windows")]
    {
        "hbt-clearance-viewer: drag-and-drop — Windows (winit OLE IDropTarget)".to_string()
    }
    #[cfg(target_os = "linux")]
    {
        linux::status_message_from_env()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        "hbt-clearance-viewer: drag-and-drop — unknown OS; use Load design / L".to_string()
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::env;

    /// What [`prepare_and_status`] should do, decided **purely** from the environment so
    /// the policy is unit-tested without mutating real process state.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum DragDropBackend {
        /// Not a Wayland session: winit XDND delivers drops. Nothing to do.
        Unaffected,
        /// Wayland + `HBT_FORCE_X11` + XWayland available: clear Wayland env so winit
        /// selects X11/XDND.
        ForceX11,
        /// `HBT_FORCE_X11` set but no `DISPLAY` — stay on Wayland.
        ForceX11Unavailable,
        /// Native Wayland: use `wayland_dnd` bridge (if compiled) or Load design / L.
        WaylandNative,
    }

    pub(super) fn decide(wayland: bool, x11: bool, force_x11: bool) -> DragDropBackend {
        if !wayland {
            return DragDropBackend::Unaffected;
        }
        if !force_x11 {
            return DragDropBackend::WaylandNative;
        }
        if x11 {
            DragDropBackend::ForceX11
        } else {
            DragDropBackend::ForceX11Unavailable
        }
    }

    fn env_set(name: &str) -> bool {
        env::var_os(name).is_some_and(|value| !value.is_empty())
    }

    fn read_env_flags() -> (bool, bool, bool) {
        let wayland = env_set("WAYLAND_DISPLAY") || env_set("WAYLAND_SOCKET");
        let x11 = env_set("DISPLAY");
        let force_x11 = env_set("HBT_FORCE_X11");
        (wayland, x11, force_x11)
    }

    pub(super) fn prepare_and_status() -> String {
        let (wayland, x11, force_x11) = read_env_flags();
        let backend = decide(wayland, x11, force_x11);
        match backend {
            DragDropBackend::ForceX11 => {
                // Safe: single-threaded, before winit event loop / Bevy task pools.
                env::remove_var("WAYLAND_DISPLAY");
                env::remove_var("WAYLAND_SOCKET");
            }
            DragDropBackend::ForceX11Unavailable
            | DragDropBackend::WaylandNative
            | DragDropBackend::Unaffected => {}
        }
        status_for(backend)
    }

    pub(super) fn status_message_from_env() -> String {
        let (wayland, x11, force_x11) = read_env_flags();
        status_for(decide(wayland, x11, force_x11))
    }

    fn status_for(backend: DragDropBackend) -> String {
        match backend {
            DragDropBackend::Unaffected => {
                "hbt-clearance-viewer: drag-and-drop — Linux X11 (winit XDND)".to_string()
            }
            DragDropBackend::ForceX11 => {
                "hbt-clearance-viewer: drag-and-drop — Linux XWayland (winit XDND via HBT_FORCE_X11; \
                 if GPU init crashes on NVIDIA, unset HBT_FORCE_X11)"
                    .to_string()
            }
            DragDropBackend::ForceX11Unavailable => {
                "hbt-clearance-viewer: drag-and-drop — Linux Wayland (HBT_FORCE_X11 ignored: no DISPLAY); \
                 use wayland_dnd bridge or Load design / L"
                    .to_string()
            }
            DragDropBackend::WaylandNative => {
                #[cfg(feature = "wayland_dnd")]
                {
                    "hbt-clearance-viewer: drag-and-drop — Linux Wayland \
                     (wl_data_device bridge; winit has no Wayland DnD)"
                        .to_string()
                }
                #[cfg(not(feature = "wayland_dnd"))]
                {
                    "hbt-clearance-viewer: drag-and-drop — Linux Wayland UNAVAILABLE \
                     (rebuild with default features / wayland_dnd, or HBT_FORCE_X11=1, \
                     or use Load design / L)"
                        .to_string()
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{decide, status_for, DragDropBackend};

        #[test]
        fn wayland_with_opt_in_and_xwayland_forces_x11() {
            assert_eq!(decide(true, true, true), DragDropBackend::ForceX11);
        }

        #[test]
        fn wayland_default_stays_native_wayland() {
            assert_eq!(decide(true, true, false), DragDropBackend::WaylandNative);
            assert_eq!(decide(true, false, false), DragDropBackend::WaylandNative);
        }

        #[test]
        fn opt_in_without_xwayland_cannot_switch() {
            assert_eq!(
                decide(true, false, true),
                DragDropBackend::ForceX11Unavailable
            );
        }

        #[test]
        fn non_wayland_session_is_untouched() {
            assert_eq!(decide(false, true, false), DragDropBackend::Unaffected);
            assert_eq!(decide(false, false, false), DragDropBackend::Unaffected);
            assert_eq!(decide(false, true, true), DragDropBackend::Unaffected);
        }

        #[test]
        fn status_for_force_x11_names_xwayland_not_plain_x11() {
            let msg = status_for(DragDropBackend::ForceX11);
            assert!(msg.contains("XWayland"), "{msg}");
            assert!(msg.contains("HBT_FORCE_X11"), "{msg}");
            assert!(!msg.contains("Linux X11 (winit XDND)"), "{msg}");
        }

        #[test]
        fn status_for_wayland_native_mentions_bridge_or_unavailable() {
            let msg = status_for(DragDropBackend::WaylandNative);
            assert!(
                msg.contains("Wayland")
                    && (msg.contains("wl_data_device") || msg.contains("UNAVAILABLE")),
                "{msg}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::drag_drop_status_message;

    #[test]
    fn status_message_is_nonempty_and_names_the_viewer() {
        let msg = drag_drop_status_message();
        assert!(msg.starts_with("hbt-clearance-viewer: drag-and-drop"));
        assert!(!msg.is_empty());
    }
}
