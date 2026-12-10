// Copyright 2026 the Druid Authors
// SPDX-License-Identifier: Apache-2.0

#[cfg(unix)]
mod unix {
    use std::any::Any;
    use std::env;
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, ExitCode, Stdio};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use druid_shell::kurbo::Size;
    use druid_shell::piet::Piet;
    use druid_shell::{
        ActivityStatus, Application, Code, IdleToken, KbKey, KeyEvent, KeyState, Region,
        WinHandler, WindowBuilder, WindowHandle,
    };

    const CHILD_ENV: &str = "DRUID_SHELL_PTY_CHILD";
    const TIMEOUT: Duration = Duration::from_secs(5);

    pub fn main_entry() -> ExitCode {
        match env::var(CHILD_ENV).as_deref() {
            Ok(mode) => child_main(mode),
            Err(_) => parent_main(),
        }
    }

    fn child_main(mode: &str) -> ExitCode {
        let app = Application::new().expect("failed to create terminal application");
        if mode == "herdr" {
            assert!(app.set_terminal_activity_identity("fixture"));
        }
        let mut builder = WindowBuilder::new(app.clone());
        builder.set_handler(Box::new(PtyHandler::default()));
        builder.set_size(Size::new(640.0, 384.0));
        let window = builder.build().expect("failed to build terminal window");
        window.show();
        app.run(None);
        ExitCode::SUCCESS
    }

    fn parent_main() -> ExitCode {
        run_supported_case();
        run_legacy_case();
        run_herdr_case();
        println!("tui PTY integration: ok");
        ExitCode::SUCCESS
    }

    fn run_supported_case() {
        let mut session = PtySession::spawn("supported");
        session.wait_for(b"\x1b[?u");
        session
            .write_all(b"\x1b[?1u\x1b[?1;2c")
            .expect("failed to answer supported keyboard query");
        session.wait_for(b"PTY_READY");
        session.wait_for(b"enhanced_modified_keys=Supported");
        session.wait_for(b"distinct_ctrl_shift=Supported");

        session
            .write_all(b"\x1b[99;6u")
            .expect("failed to send enhanced Ctrl+Shift+C");
        session.wait_for(b"PTY_KEY=ctrl_shift_c");

        session
            .write_all(b"\x1b[200~pasted text\x1b[201~")
            .expect("failed to send bracketed paste");
        session.wait_for(b"PTY_PASTE=pasted text");
        let output = session.finish_success();

        assert!(output.windows(5).any(|bytes| bytes == b"\x1b[>3u"));
        assert!(output.windows(5).any(|bytes| bytes == b"\x1b[<1u"));
        assert!(output.windows(8).any(|bytes| bytes == b"\x1b[?2004h"));
        assert!(output.windows(8).any(|bytes| bytes == b"\x1b[?1000h"));
        assert_cleanup(&output);
        assert!(!output.windows(9).any(|bytes| bytes == b"\x1b]7501;"));
    }

    fn run_legacy_case() {
        let mut session = PtySession::spawn("legacy");
        session.wait_for(b"\x1b[?u");
        session
            .write_all(b"\x1b[?1;2c")
            .expect("failed to answer unsupported keyboard query");
        session.wait_for(b"PTY_READY");
        session.wait_for(b"enhanced_modified_keys=Unsupported");
        session.wait_for(b"distinct_ctrl_shift=Unsupported");

        session
            .write_all(b"\x03")
            .expect("failed to send legacy Ctrl+C");
        let output = session.finish_success();

        assert!(!output.windows(5).any(|bytes| bytes == b"\x1b[>3u"));
        assert!(!output.windows(5).any(|bytes| bytes == b"\x1b[<1u"));
        assert!(!output
            .windows(17)
            .any(|bytes| bytes == b"PTY_KEY=ctrl_shift_c"));
        assert_cleanup(&output);
        assert!(!output.windows(9).any(|bytes| bytes == b"\x1b]7501;"));
    }

    fn run_herdr_case() {
        let mut session = PtySession::spawn("herdr");
        session.wait_for(b"\x1b[?u");
        session
            .write_all(b"\x1b[?1u\x1b[?1;2c")
            .expect("failed to answer supported keyboard query");
        session.wait_for(b"PTY_READY");
        session.wait_for(b"host_activity=Supported");
        session.wait_for(b"\x1b]7501;state=working:app=fixture\x1b\\");
        session
            .write_all(b"\x1b[200~close\x1b[201~")
            .expect("failed to close Herdr integration fixture");
        let output = session.finish_success();

        assert_cleanup(&output);
        let clear = b"\x1b]7501;state=clear";
        assert!(!output.windows(clear.len()).any(|bytes| bytes == clear));
    }

    fn assert_cleanup(output: &[u8]) {
        assert!(output.windows(8).any(|bytes| bytes == b"\x1b[?2004l"));
        assert!(output.windows(8).any(|bytes| bytes == b"\x1b[?1000l"));
        assert!(output.windows(8).any(|bytes| bytes == b"\x1b[?1049l"));
        assert!(output.windows(6).any(|bytes| bytes == b"\x1b[?25h"));
    }

    #[derive(Default)]
    struct PtyHandler {
        handle: Option<WindowHandle>,
    }

    impl PtyHandler {
        fn write_marker(text: &str) {
            let mut output = io::stdout().lock();
            writeln!(output, "{text}").expect("failed to write PTY marker");
            output.flush().expect("failed to flush PTY marker");
        }
    }

    impl WinHandler for PtyHandler {
        fn connect(&mut self, handle: &WindowHandle) {
            self.handle = Some(handle.clone());
            let mut idle = handle
                .get_idle_handle()
                .expect("terminal window has no idle handle");
            idle.schedule_idle(IdleToken::new(1));
        }

        fn prepare_paint(&mut self) {}

        fn paint(&mut self, _piet: &mut Piet, _invalid: &Region) {}

        fn idle(&mut self, _token: IdleToken) {
            let capabilities = Application::global().terminal_capabilities();
            Self::write_marker(&format!(
                "PTY_READY enhanced_modified_keys={:?} distinct_ctrl_shift={:?} \
                 bracketed_paste={:?} clipboard_write={:?} host_activity={:?}",
                capabilities.enhanced_modified_keys,
                capabilities.distinct_ctrl_shift,
                capabilities.bracketed_paste,
                capabilities.clipboard_write,
                capabilities.host_activity,
            ));
            if let Some(handle) = &self.handle {
                handle.set_activity_status(ActivityStatus::Working);
            }
        }

        fn key_down(&mut self, event: KeyEvent) -> bool {
            if event.state == KeyState::Down
                && event.code == Code::KeyC
                && event.mods.ctrl()
                && event.mods.shift()
                && matches!(&event.key, KbKey::Character(text) if text.eq_ignore_ascii_case("c"))
            {
                Self::write_marker("PTY_KEY=ctrl_shift_c");
                return true;
            }
            false
        }

        fn paste(&mut self, clipboard: druid_shell::Clipboard) -> bool {
            let Some(text) = clipboard.get_string() else {
                return false;
            };
            Self::write_marker(&format!("PTY_PASTE={text}"));
            if let Some(handle) = &self.handle {
                handle.close();
            }
            true
        }

        fn request_close(&mut self) {
            if let Some(handle) = &self.handle {
                handle.close();
            }
        }

        fn as_any(&mut self) -> &mut dyn Any {
            self
        }
    }

    struct PtySession {
        child: Option<Child>,
        master: Option<File>,
        output: Arc<Mutex<Vec<u8>>>,
        reader: Option<JoinHandle<()>>,
    }

    impl PtySession {
        fn spawn(mode: &str) -> Self {
            let mut master_fd = -1;
            let mut slave_fd = -1;
            let result = unsafe {
                libc::openpty(
                    &mut master_fd,
                    &mut slave_fd,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(result, 0, "openpty failed: {}", io::Error::last_os_error());

            let master = unsafe { File::from_raw_fd(master_fd) };
            let slave = unsafe { File::from_raw_fd(slave_fd) };
            let mut command = Command::new(env::current_exe().expect("missing test executable"));
            command
                .env(CHILD_ENV, mode)
                .env("TERM", "xterm-256color")
                .env_remove("HERDR_ENV")
                .env_remove("TERM_PROGRAM");
            if mode == "herdr" {
                command
                    .env("HC_TERMINAL_ID", "t-test")
                    .env("HC_TERMINAL_SOCKET", "/tmp/herdr-test.sock");
            } else {
                command
                    .env_remove("HC_TERMINAL_ID")
                    .env_remove("HC_TERMINAL_SOCKET");
            }
            command
                .stdin(Stdio::from(
                    slave.try_clone().expect("failed to clone PTY slave"),
                ))
                .stdout(Stdio::from(
                    slave.try_clone().expect("failed to clone PTY slave"),
                ))
                .stderr(Stdio::from(slave));

            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }

            let child = command.spawn().expect("failed to spawn PTY child");
            let reader_master = master.try_clone().expect("failed to clone PTY master");
            let output = Arc::new(Mutex::new(Vec::new()));
            let reader_output = output.clone();
            let reader = thread::spawn(move || {
                let mut reader = reader_master;
                let mut buffer = [0_u8; 4096];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => reader_output
                            .lock()
                            .expect("PTY output lock poisoned")
                            .extend_from_slice(&buffer[..count]),
                    }
                }
            });

            Self {
                child: Some(child),
                master: Some(master),
                output,
                reader: Some(reader),
            }
        }

        fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
            let master = self.master.as_mut().expect("PTY master already closed");
            master.write_all(bytes)?;
            master.flush()
        }

        fn wait_for(&self, needle: &[u8]) {
            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                if self
                    .output
                    .lock()
                    .expect("PTY output lock poisoned")
                    .windows(needle.len())
                    .any(|bytes| bytes == needle)
                {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!(
                "timed out waiting for {:?}; output: {:?}",
                String::from_utf8_lossy(needle),
                String::from_utf8_lossy(&self.output.lock().expect("PTY output lock poisoned"))
            );
        }

        fn finish_success(mut self) -> Vec<u8> {
            let deadline = Instant::now() + TIMEOUT;
            let status = loop {
                let child = self.child.as_mut().expect("PTY child already finished");
                if let Some(status) = child.try_wait().expect("failed to wait for PTY child") {
                    break status;
                }
                if Instant::now() >= deadline {
                    child.kill().ok();
                    panic!("PTY child did not exit");
                }
                thread::sleep(Duration::from_millis(10));
            };
            self.child.take();
            assert!(status.success(), "PTY child exited with {status}");

            drop(self.master.take());
            self.reader
                .take()
                .expect("missing PTY reader")
                .join()
                .expect("PTY reader panicked");
            self.output
                .lock()
                .expect("PTY output lock poisoned")
                .clone()
        }
    }

    impl Drop for PtySession {
        fn drop(&mut self) {
            if let Some(child) = self.child.as_mut() {
                child.kill().ok();
                child.wait().ok();
            }
        }
    }
}

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    unix::main_entry()
}

#[cfg(not(unix))]
fn main() {
    println!("tui PTY integration: skipped on non-Unix hosts");
}
