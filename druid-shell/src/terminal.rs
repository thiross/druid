// Copyright 2026 the Druid Authors
// SPDX-License-Identifier: Apache-2.0

//! Terminal-host capability and activity status types.

use std::collections::VecDeque;
use std::env;
use std::ffi::OsStr;
use std::io::{self, stdin, stdout, IsTerminal, Write};

/// Whether a terminal feature was detected as supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityState {
    /// The feature is available and safe to use.
    Supported,
    /// The terminal explicitly does not support the feature.
    Unsupported,
    /// The feature could not be detected reliably.
    Unknown,
}

/// A snapshot of the terminal capabilities negotiated by this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCapabilities {
    /// Whether modified keys use an unambiguous terminal encoding.
    pub enhanced_modified_keys: CapabilityState,
    /// Whether `Ctrl` and `Ctrl+Shift` combinations remain distinct.
    pub distinct_ctrl_shift: CapabilityState,
    /// Whether bracketed paste can be delivered to the application.
    pub bracketed_paste: CapabilityState,
    /// Whether the backend can write text to the terminal clipboard.
    pub clipboard_write: CapabilityState,
    /// Whether the backend has a supported host activity provider.
    pub host_activity: CapabilityState,
}

impl Default for TerminalCapabilities {
    fn default() -> Self {
        Self {
            enhanced_modified_keys: CapabilityState::Unknown,
            distinct_ctrl_shift: CapabilityState::Unknown,
            bracketed_paste: CapabilityState::Unknown,
            clipboard_write: CapabilityState::Unknown,
            host_activity: CapabilityState::Unknown,
        }
    }
}

/// A backend-neutral description of application activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityStatus {
    /// The application is ready for input and has no active work.
    Idle,
    /// The application is processing a request or running tools.
    Working,
    /// The application is waiting for a user decision.
    Blocked,
    /// A bounded unit of work has completed.
    Done,
    /// Host activity reporting is not available.
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostStatusProvider {
    Herdr,
}

pub(crate) struct HostStatusSink {
    provider: Option<HostStatusProvider>,
    active: bool,
    last_status: Option<ActivityStatus>,
    pending_statuses: VecDeque<ActivityStatus>,
}

const MAX_PENDING_STATUSES: usize = 16;

impl HostStatusSink {
    pub(crate) fn from_environment() -> Self {
        let provider = herdr_attached().then_some(HostStatusProvider::Herdr);
        Self {
            provider,
            active: false,
            last_status: None,
            pending_statuses: VecDeque::new(),
        }
    }

    pub(crate) fn activate(&mut self) {
        self.active = self.provider.is_some();
        self.last_status = None;
        self.pending_statuses.clear();
    }

    pub(crate) fn set(&mut self, status: ActivityStatus) {
        if !self.active || status == ActivityStatus::Unavailable {
            return;
        }
        if self.pending_statuses.is_empty() && self.last_status == Some(status)
            || self.pending_statuses.back() == Some(&status)
        {
            return;
        }
        if self.pending_statuses.len() >= MAX_PENDING_STATUSES {
            let compactable = self.pending_statuses.iter().position(|pending| {
                matches!(pending, ActivityStatus::Working | ActivityStatus::Idle)
            });
            if let Some(index) = compactable {
                self.pending_statuses.remove(index);
            } else {
                self.pending_statuses.pop_front();
            }
        }
        self.pending_statuses.push_back(status);
    }

    pub(crate) fn flush(&mut self) {
        self.flush_with(write_status_bytes);
    }

    pub(crate) fn deactivate_with(&mut self, mut write: impl FnMut(&[u8]) -> io::Result<()>) {
        self.flush_with(&mut write);
        if self.active && self.last_status.is_some() {
            let _ = write(clear_status_bytes());
        }
        self.active = false;
        self.last_status = None;
        self.pending_statuses.clear();
    }

    fn flush_with(&mut self, mut write: impl FnMut(&[u8]) -> io::Result<()>) {
        if !self.active {
            return;
        }
        while let Some(status) = self.pending_statuses.pop_front() {
            let Some(bytes) = encode_status(self.provider, status) else {
                continue;
            };
            if write(bytes).is_err() {
                break;
            }
            self.last_status = Some(status);
        }
    }
}

pub(crate) fn initial_capabilities() -> TerminalCapabilities {
    TerminalCapabilities {
        host_activity: if herdr_attached() {
            CapabilityState::Supported
        } else {
            CapabilityState::Unsupported
        },
        ..TerminalCapabilities::default()
    }
}

pub(crate) fn keyboard_capability_states(
    result: io::Result<bool>,
    false_means_unknown: bool,
) -> (CapabilityState, CapabilityState) {
    match result {
        Ok(true) => (CapabilityState::Supported, CapabilityState::Supported),
        Ok(false) if false_means_unknown => (CapabilityState::Unknown, CapabilityState::Unknown),
        Ok(false) => (CapabilityState::Unsupported, CapabilityState::Unsupported),
        Err(_) => (CapabilityState::Unknown, CapabilityState::Unknown),
    }
}

pub(crate) fn terminal_io_is_attached() -> bool {
    stdin().is_terminal() && stdout().is_terminal()
}

pub(crate) fn finalize_capabilities(
    capabilities: &mut TerminalCapabilities,
    keyboard: (CapabilityState, CapabilityState),
    bracketed_paste: CapabilityState,
    clipboard_write: CapabilityState,
) {
    capabilities.enhanced_modified_keys = keyboard.0;
    capabilities.distinct_ctrl_shift = keyboard.1;
    capabilities.bracketed_paste = bracketed_paste;
    capabilities.clipboard_write = clipboard_write;
}

fn herdr_attached() -> bool {
    env::var_os("HERDR_ENV").as_deref() == Some(OsStr::new("1"))
}

fn encode_status(
    provider: Option<HostStatusProvider>,
    status: ActivityStatus,
) -> Option<&'static [u8]> {
    // Herdr OSC 7501 records are colon-separated key=value pairs. The fixed
    // identity and bounded states keep this adapter free of user-controlled
    // terminal payloads.
    let (Some(HostStatusProvider::Herdr), Some(state)) = (provider, herdr_state(status)) else {
        return None;
    };
    Some(match state {
        b"idle" => b"\x1b]7501;state=idle:app=gii\x1b\\",
        b"working" => b"\x1b]7501;state=working:app=gii\x1b\\",
        b"blocked" => b"\x1b]7501;state=blocked:app=gii\x1b\\",
        b"done" => b"\x1b]7501;state=done:app=gii\x1b\\",
        _ => unreachable!("fixed Herdr activity states"),
    })
}

fn herdr_state(status: ActivityStatus) -> Option<&'static [u8]> {
    match status {
        ActivityStatus::Idle => Some(b"idle"),
        ActivityStatus::Working => Some(b"working"),
        ActivityStatus::Blocked => Some(b"blocked"),
        ActivityStatus::Done => Some(b"done"),
        ActivityStatus::Unavailable => None,
    }
}

fn clear_status_bytes() -> &'static [u8] {
    b"\x1b]7501;state=clear:app=gii\x1b\\"
}

pub(crate) fn write_status_bytes(bytes: &[u8]) -> io::Result<()> {
    let mut output = stdout().lock();
    output.write_all(bytes)?;
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn herdr_status_uses_confirmed_framing() {
        assert_eq!(
            encode_status(Some(HostStatusProvider::Herdr), ActivityStatus::Working),
            Some(b"\x1b]7501;state=working:app=gii\x1b\\".as_slice())
        );
        assert_eq!(
            encode_status(Some(HostStatusProvider::Herdr), ActivityStatus::Done),
            Some(b"\x1b]7501;state=done:app=gii\x1b\\".as_slice())
        );
    }

    #[test]
    fn unavailable_and_missing_provider_do_not_emit_status() {
        assert_eq!(
            encode_status(Some(HostStatusProvider::Herdr), ActivityStatus::Unavailable),
            None
        );
        assert_eq!(encode_status(None, ActivityStatus::Working), None);
    }

    #[test]
    fn keyboard_probe_preserves_failed_and_negative_results() {
        assert_eq!(
            keyboard_capability_states(Ok(true), false),
            (CapabilityState::Supported, CapabilityState::Supported)
        );
        assert_eq!(
            keyboard_capability_states(Ok(false), false),
            (CapabilityState::Unsupported, CapabilityState::Unsupported)
        );
        assert_eq!(
            keyboard_capability_states(Ok(false), true),
            (CapabilityState::Unknown, CapabilityState::Unknown)
        );
        assert_eq!(
            keyboard_capability_states(Err(io::Error::other("query failed")), false),
            (CapabilityState::Unknown, CapabilityState::Unknown)
        );
    }

    #[test]
    fn status_is_deduplicated_after_a_successful_write() {
        let mut sink = HostStatusSink {
            provider: Some(HostStatusProvider::Herdr),
            active: true,
            last_status: None,
            pending_statuses: VecDeque::new(),
        };
        let mut writes = Vec::new();
        sink.set(ActivityStatus::Working);
        sink.set(ActivityStatus::Working);
        sink.flush_with(|bytes| {
            writes.push(bytes.to_vec());
            Ok(())
        });
        sink.flush_with(|bytes| {
            writes.push(bytes.to_vec());
            Ok(())
        });
        sink.set(ActivityStatus::Blocked);
        sink.flush_with(|bytes| {
            writes.push(bytes.to_vec());
            Ok(())
        });
        assert_eq!(
            writes,
            vec![
                b"\x1b]7501;state=working:app=gii\x1b\\".to_vec(),
                b"\x1b]7501;state=blocked:app=gii\x1b\\".to_vec(),
            ]
        );
    }

    #[test]
    fn status_queue_preserves_done_before_idle() {
        let mut sink = HostStatusSink {
            provider: Some(HostStatusProvider::Herdr),
            active: true,
            last_status: None,
            pending_statuses: VecDeque::new(),
        };
        sink.set(ActivityStatus::Working);
        sink.set(ActivityStatus::Done);
        sink.set(ActivityStatus::Idle);
        let mut writes = Vec::new();
        sink.flush_with(|bytes| {
            writes.push(bytes.to_vec());
            Ok(())
        });
        assert_eq!(
            writes,
            vec![
                b"\x1b]7501;state=working:app=gii\x1b\\".to_vec(),
                b"\x1b]7501;state=done:app=gii\x1b\\".to_vec(),
                b"\x1b]7501;state=idle:app=gii\x1b\\".to_vec(),
            ]
        );
    }

    #[test]
    fn deactivation_flushes_pending_status_before_clearing() {
        let mut sink = HostStatusSink {
            provider: Some(HostStatusProvider::Herdr),
            active: true,
            last_status: None,
            pending_statuses: VecDeque::new(),
        };
        sink.set(ActivityStatus::Done);
        let mut writes = Vec::new();
        sink.deactivate_with(|bytes| {
            writes.push(bytes.to_vec());
            Ok(())
        });
        assert_eq!(
            writes,
            vec![
                b"\x1b]7501;state=done:app=gii\x1b\\".to_vec(),
                b"\x1b]7501;state=clear:app=gii\x1b\\".to_vec(),
            ]
        );
    }

    #[test]
    fn failed_status_write_is_retried_by_a_later_transition() {
        let mut sink = HostStatusSink {
            provider: Some(HostStatusProvider::Herdr),
            active: true,
            last_status: None,
            pending_statuses: VecDeque::new(),
        };
        let mut attempts = 0;
        sink.set(ActivityStatus::Working);
        sink.flush_with(|_| {
            attempts += 1;
            Err(io::Error::other("host unavailable"))
        });
        sink.set(ActivityStatus::Working);
        sink.flush_with(|_| {
            attempts += 1;
            Ok(())
        });
        assert_eq!(attempts, 2);
    }
}
