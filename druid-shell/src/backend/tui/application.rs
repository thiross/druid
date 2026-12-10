// Copyright 2026 the Druid Authors
// SPDX-License-Identifier: Apache-2.0

//! Terminal implementation of application-level features.

use std::cell::RefCell;
use std::io::{self, stdout};
use std::rc::Rc;
use std::time::Duration;

use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::DefaultTerminal;

use super::clipboard::Clipboard;
use super::error::Error;
use super::window::WindowState;
use crate::application::AppHandler;
use crate::terminal::{
    finalize_capabilities, keyboard_capability_states, terminal_io_is_attached, CapabilityState,
    HostStatusSink, TerminalCapabilities,
};

const MAX_POLL_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Default)]
pub(crate) struct AppState {
    pub(crate) windows: Vec<Rc<WindowState>>,
    pub(crate) quit: bool,
}

#[derive(Clone)]
pub(crate) struct Application {
    pub(crate) state: Rc<RefCell<AppState>>,
    pub(crate) capabilities: Rc<RefCell<TerminalCapabilities>>,
    pub(crate) status_sink: Rc<RefCell<HostStatusSink>>,
}

impl Application {
    pub fn new() -> Result<Application, Error> {
        let status_sink = HostStatusSink::from_environment();
        let capabilities = Rc::new(RefCell::new(TerminalCapabilities {
            host_activity: status_sink.host_activity_capability(),
            ..TerminalCapabilities::default()
        }));
        Ok(Application {
            state: Rc::new(RefCell::new(AppState::default())),
            capabilities,
            status_sink: Rc::new(RefCell::new(status_sink)),
        })
    }

    pub fn run(self, _handler: Option<Box<dyn AppHandler>>) {
        if self.state.borrow().windows.is_empty() {
            return;
        }

        let mut terminal = match ratatui::try_init() {
            Ok(terminal) => terminal,
            Err(error) => {
                tracing::error!("failed to initialize terminal: {error}");
                return;
            }
        };

        let mut terminal_guard =
            TerminalGuard::start(self.capabilities.clone(), self.status_sink.clone());
        if let Ok(area) = terminal.size() {
            for window in self.state.borrow().windows.clone() {
                window.set_terminal_size(area.width, area.height);
            }
        }
        if let Some(window) = self.state.borrow().windows.first() {
            window.focus();
        }

        finish_run_loop(
            &mut terminal_guard,
            run_loop(&self.state, &self.status_sink, &mut terminal),
        );

        for window in self.state.borrow().windows.clone() {
            window.destroy();
        }
        self.state.borrow_mut().windows.clear();
    }

    pub fn quit(&self) {
        self.state.borrow_mut().quit = true;
    }

    pub fn clipboard(&self) -> Clipboard {
        Clipboard::default()
    }

    pub fn terminal_capabilities(&self) -> TerminalCapabilities {
        *self.capabilities.borrow()
    }

    pub fn set_terminal_activity_identity(&self, identity: &str) -> bool {
        let accepted = {
            let mut sink = self.status_sink.borrow_mut();
            let accepted = sink.set_identity(identity);
            self.capabilities.borrow_mut().host_activity = sink.host_activity_capability();
            accepted
        };
        accepted
    }

    pub fn get_locale() -> String {
        let locale = std::env::var("LC_ALL")
            .or_else(|_| std::env::var("LC_MESSAGES"))
            .or_else(|_| std::env::var("LANG"))
            .unwrap_or_else(|_| "en-US".to_string());
        let locale = locale
            .split(['.', '@'])
            .next()
            .unwrap_or("en-US")
            .replace('_', "-");
        if locale.is_empty() {
            "en-US".to_string()
        } else {
            locale
        }
    }
}

fn finish_run_loop(guard: &mut TerminalGuard, result: io::Result<()>) {
    if let Err(error) = result {
        tracing::error!("terminal run loop stopped: {error}");
    }
    guard.restore();
}

struct TerminalGuard {
    mouse_capture: bool,
    bracketed_paste: bool,
    keyboard_enhancement: bool,
    status_sink: Rc<RefCell<HostStatusSink>>,
    restored: bool,
    io: Box<dyn TerminalModeIo>,
}

impl TerminalGuard {
    fn start(
        capabilities: Rc<RefCell<TerminalCapabilities>>,
        status_sink: Rc<RefCell<HostStatusSink>>,
    ) -> Self {
        Self::start_with(
            capabilities,
            status_sink,
            Box::new(CrosstermTerminalModeIo),
            terminal_io_is_attached(),
        )
    }

    fn start_with(
        capabilities: Rc<RefCell<TerminalCapabilities>>,
        status_sink: Rc<RefCell<HostStatusSink>>,
        mut io: Box<dyn TerminalModeIo>,
        attached: bool,
    ) -> Self {
        status_sink.borrow_mut().activate();

        let mouse_capture = io.enable_mouse_capture().is_ok();
        let bracketed_paste = attached && io.enable_bracketed_paste().is_ok();
        let mut keyboard = if attached {
            keyboard_capability_states(io.query_keyboard_enhancement(), cfg!(windows))
        } else {
            (CapabilityState::Unsupported, CapabilityState::Unsupported)
        };
        let keyboard_enhancement = keyboard.0 == CapabilityState::Supported
            && io
                .push_keyboard_enhancement(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_EVENT_TYPES,
                )
                .is_ok();
        if keyboard.0 == CapabilityState::Supported && !keyboard_enhancement {
            keyboard = (CapabilityState::Unsupported, CapabilityState::Unsupported);
        }
        let mut current = capabilities.borrow_mut();
        finalize_capabilities(
            &mut current,
            keyboard,
            if bracketed_paste {
                CapabilityState::Supported
            } else {
                CapabilityState::Unsupported
            },
        );
        drop(current);

        Self {
            mouse_capture,
            bracketed_paste,
            keyboard_enhancement,
            status_sink,
            restored: false,
            io,
        }
    }

    fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        if let Ok(mut sink) = self.status_sink.try_borrow_mut() {
            sink.deactivate();
        }
        if self.keyboard_enhancement {
            if self.io.pop_keyboard_enhancement().is_err() {
                tracing::warn!("failed to restore terminal keyboard enhancement");
            }
            self.keyboard_enhancement = false;
        }
        if self.bracketed_paste {
            if self.io.disable_bracketed_paste().is_err() {
                tracing::warn!("failed to restore terminal bracketed paste");
            }
            self.bracketed_paste = false;
        }
        if self.mouse_capture {
            if self.io.disable_mouse_capture().is_err() {
                tracing::warn!("failed to restore terminal mouse capture");
            }
            self.mouse_capture = false;
        }
        if let Err(error) = self.io.restore_terminal() {
            tracing::error!("failed to restore terminal: {error}");
        }
    }
}

trait TerminalModeIo {
    fn query_keyboard_enhancement(&mut self) -> io::Result<bool>;
    fn push_keyboard_enhancement(&mut self, flags: KeyboardEnhancementFlags) -> io::Result<()>;
    fn pop_keyboard_enhancement(&mut self) -> io::Result<()>;
    fn enable_mouse_capture(&mut self) -> io::Result<()>;
    fn disable_mouse_capture(&mut self) -> io::Result<()>;
    fn enable_bracketed_paste(&mut self) -> io::Result<()>;
    fn disable_bracketed_paste(&mut self) -> io::Result<()>;
    fn restore_terminal(&mut self) -> io::Result<()>;
}

struct CrosstermTerminalModeIo;

impl TerminalModeIo for CrosstermTerminalModeIo {
    fn query_keyboard_enhancement(&mut self) -> io::Result<bool> {
        ratatui::crossterm::terminal::supports_keyboard_enhancement()
    }

    fn push_keyboard_enhancement(&mut self, flags: KeyboardEnhancementFlags) -> io::Result<()> {
        execute!(stdout(), PushKeyboardEnhancementFlags(flags))
    }

    fn pop_keyboard_enhancement(&mut self) -> io::Result<()> {
        execute!(stdout(), PopKeyboardEnhancementFlags)
    }

    fn enable_mouse_capture(&mut self) -> io::Result<()> {
        execute!(stdout(), EnableMouseCapture)
    }

    fn disable_mouse_capture(&mut self) -> io::Result<()> {
        execute!(stdout(), DisableMouseCapture)
    }

    fn enable_bracketed_paste(&mut self) -> io::Result<()> {
        execute!(stdout(), EnableBracketedPaste)
    }

    fn disable_bracketed_paste(&mut self) -> io::Result<()> {
        execute!(stdout(), DisableBracketedPaste)
    }

    fn restore_terminal(&mut self) -> io::Result<()> {
        ratatui::try_restore()
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

fn run_loop(
    state: &Rc<RefCell<AppState>>,
    status_sink: &Rc<RefCell<HostStatusSink>>,
    terminal: &mut DefaultTerminal,
) -> io::Result<()> {
    loop {
        if state.borrow().quit {
            break;
        }

        let windows = state.borrow().windows.clone();
        if windows.is_empty() {
            break;
        }

        for window in &windows {
            window.process_timers();
            window.process_idle();
        }

        let windows = state.borrow().windows.clone();
        for window in &windows {
            if window.should_draw() {
                terminal.draw(|frame| window.paint(frame))?;
            }
        }
        if let Ok(mut sink) = status_sink.try_borrow_mut() {
            sink.flush();
        }

        cleanup_closed_windows(state);
        if state.borrow().quit || state.borrow().windows.is_empty() {
            break;
        }

        let windows = state.borrow().windows.clone();
        let has_pending_work = windows.iter().any(|window| window.has_pending_work());
        let timeout = if has_pending_work {
            Duration::ZERO
        } else {
            MAX_POLL_INTERVAL
        };

        if event::poll(timeout)? {
            let event = event::read()?;
            for window in &windows {
                window.handle_event(event.clone());
            }
        }

        cleanup_closed_windows(state);
    }

    Ok(())
}

fn cleanup_closed_windows(state: &Rc<RefCell<AppState>>) {
    let closed: Vec<_> = state
        .borrow()
        .windows
        .iter()
        .filter(|window| window.is_closed())
        .cloned()
        .collect();
    for window in closed {
        window.destroy();
    }
    state
        .borrow_mut()
        .windows
        .retain(|window| !window.is_closed());
}

pub fn init_harness() {}

#[cfg(any(target_os = "freebsd", target_os = "linux", target_os = "openbsd"))]
impl crate::platform::linux::ApplicationExt for crate::Application {
    fn primary_clipboard(&self) -> crate::Clipboard {
        crate::Clipboard(Clipboard::default())
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{catch_unwind, AssertUnwindSafe};

    use super::*;

    #[derive(Clone)]
    struct RecordingTerminalIo {
        log: Rc<RefCell<Vec<&'static str>>>,
        keyboard_supported: bool,
        keyboard_push_succeeds: bool,
    }

    impl TerminalModeIo for RecordingTerminalIo {
        fn query_keyboard_enhancement(&mut self) -> io::Result<bool> {
            self.log.borrow_mut().push("query-keyboard");
            Ok(self.keyboard_supported)
        }

        fn push_keyboard_enhancement(
            &mut self,
            _flags: KeyboardEnhancementFlags,
        ) -> io::Result<()> {
            self.log.borrow_mut().push("push-keyboard");
            if self.keyboard_push_succeeds {
                Ok(())
            } else {
                Err(io::Error::other("unsupported"))
            }
        }

        fn pop_keyboard_enhancement(&mut self) -> io::Result<()> {
            self.log.borrow_mut().push("pop-keyboard");
            Ok(())
        }

        fn enable_mouse_capture(&mut self) -> io::Result<()> {
            self.log.borrow_mut().push("enable-mouse");
            Ok(())
        }

        fn disable_mouse_capture(&mut self) -> io::Result<()> {
            self.log.borrow_mut().push("disable-mouse");
            Ok(())
        }

        fn enable_bracketed_paste(&mut self) -> io::Result<()> {
            self.log.borrow_mut().push("enable-paste");
            Ok(())
        }

        fn disable_bracketed_paste(&mut self) -> io::Result<()> {
            self.log.borrow_mut().push("disable-paste");
            Ok(())
        }

        fn restore_terminal(&mut self) -> io::Result<()> {
            self.log.borrow_mut().push("restore-terminal");
            Ok(())
        }
    }

    #[test]
    fn negotiated_capabilities_reflect_successful_mode_setup() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let capabilities = Rc::new(RefCell::new(TerminalCapabilities::default()));
        let status_sink = Rc::new(RefCell::new(HostStatusSink::from_environment()));
        let io = RecordingTerminalIo {
            log: log.clone(),
            keyboard_supported: true,
            keyboard_push_succeeds: true,
        };
        let guard =
            TerminalGuard::start_with(capabilities.clone(), status_sink, Box::new(io), true);

        let capabilities = *capabilities.borrow();
        assert_eq!(
            capabilities.enhanced_modified_keys,
            CapabilityState::Supported
        );
        assert_eq!(capabilities.distinct_ctrl_shift, CapabilityState::Supported);
        assert_eq!(capabilities.bracketed_paste, CapabilityState::Supported);
        drop(guard);
        assert_eq!(
            *log.borrow(),
            vec![
                "enable-mouse",
                "enable-paste",
                "query-keyboard",
                "push-keyboard",
                "pop-keyboard",
                "disable-paste",
                "disable-mouse",
                "restore-terminal",
            ]
        );
    }

    #[test]
    fn failed_keyboard_activation_is_not_reported_as_supported() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let capabilities = Rc::new(RefCell::new(TerminalCapabilities::default()));
        let status_sink = Rc::new(RefCell::new(HostStatusSink::from_environment()));
        let io = RecordingTerminalIo {
            log,
            keyboard_supported: true,
            keyboard_push_succeeds: false,
        };
        let _guard =
            TerminalGuard::start_with(capabilities.clone(), status_sink, Box::new(io), true);

        let capabilities = *capabilities.borrow();
        assert_eq!(
            capabilities.enhanced_modified_keys,
            CapabilityState::Unsupported
        );
        assert_eq!(
            capabilities.distinct_ctrl_shift,
            CapabilityState::Unsupported
        );
    }

    #[test]
    fn terminal_modes_restore_during_unwind() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let capabilities = Rc::new(RefCell::new(TerminalCapabilities::default()));
        let status_sink = Rc::new(RefCell::new(HostStatusSink::from_environment()));
        let io = RecordingTerminalIo {
            log: log.clone(),
            keyboard_supported: true,
            keyboard_push_succeeds: true,
        };

        let result = catch_unwind(AssertUnwindSafe(|| {
            let _guard = TerminalGuard::start_with(capabilities, status_sink, Box::new(io), true);
            panic!("simulated run-loop panic");
        }));

        assert!(result.is_err());
        let log = log.borrow();
        assert!(log.contains(&"pop-keyboard"));
        assert!(log.contains(&"disable-paste"));
        assert!(log.contains(&"disable-mouse"));
        assert_eq!(log.last(), Some(&"restore-terminal"));
    }

    #[test]
    fn terminal_modes_restore_after_run_loop_error() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let capabilities = Rc::new(RefCell::new(TerminalCapabilities::default()));
        let status_sink = Rc::new(RefCell::new(HostStatusSink::from_environment()));
        let io = RecordingTerminalIo {
            log: log.clone(),
            keyboard_supported: true,
            keyboard_push_succeeds: true,
        };
        let mut guard = TerminalGuard::start_with(capabilities, status_sink, Box::new(io), true);

        finish_run_loop(
            &mut guard,
            Err(io::Error::other("simulated run-loop error")),
        );

        let log = log.borrow();
        assert!(log.contains(&"pop-keyboard"));
        assert!(log.contains(&"disable-paste"));
        assert!(log.contains(&"disable-mouse"));
        assert_eq!(log.last(), Some(&"restore-terminal"));
    }
}
