// Copyright 2026 the Druid Authors
// SPDX-License-Identifier: Apache-2.0

//! Terminal-host capability and activity status types.

use std::collections::VecDeque;
use std::env;
use std::io::{self, stdin, stdout, IsTerminal, Write};

const MAX_ACTIVITY_IDENTITY_BYTES: usize = 64;
const MAX_PENDING_STATUSES: usize = 16;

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

/// A process-local, best-effort semantic activity sink.
pub(crate) struct HostStatusSink {
    provider: Option<HostStatusProvider>,
    identity: Option<String>,
    active: bool,
    last_status: Option<ActivityStatus>,
    pending: VecDeque<ActivityStatus>,
}

impl HostStatusSink {
    pub(crate) fn from_environment() -> Self {
        Self::from_vars(|name| env::var_os(name))
    }

    fn from_vars(mut var: impl FnMut(&str) -> Option<std::ffi::OsString>) -> Self {
        let provider = var("HC_TERMINAL_ID")
            .filter(|value| !value.is_empty())
            .zip(var("HC_TERMINAL_SOCKET").filter(|value| !value.is_empty()))
            .map(|_| HostStatusProvider::Herdr);
        Self {
            provider,
            identity: None,
            active: false,
            last_status: None,
            pending: VecDeque::new(),
        }
    }

    pub(crate) fn set_identity(&mut self, identity: &str) -> bool {
        if !valid_activity_identity(identity) {
            self.identity = None;
            self.pending.clear();
            self.active = false;
            return false;
        }
        self.identity = Some(identity.to_owned());
        self.active = self.provider.is_some();
        true
    }

    pub(crate) fn host_activity_capability(&self) -> CapabilityState {
        match (&self.provider, &self.identity) {
            (Some(_), Some(_)) => CapabilityState::Supported,
            (Some(_), None) => CapabilityState::Unknown,
            (None, _) => CapabilityState::Unsupported,
        }
    }

    pub(crate) fn activate(&mut self) {
        self.active = self.provider.is_some() && self.identity.is_some();
        self.last_status = None;
        self.pending.clear();
    }

    pub(crate) fn set(&mut self, status: ActivityStatus) {
        if !self.active || status == ActivityStatus::Unavailable {
            return;
        }
        if self.pending.is_empty() && self.last_status == Some(status)
            || self.pending.back() == Some(&status)
        {
            return;
        }
        if self.pending.len() >= MAX_PENDING_STATUSES {
            if let Some(index) = self.pending.iter().position(|pending| {
                matches!(pending, ActivityStatus::Idle | ActivityStatus::Working)
            }) {
                self.pending.remove(index);
            } else {
                self.pending.pop_front();
            }
        }
        self.pending.push_back(status);
    }

    pub(crate) fn flush(&mut self) {
        self.flush_with(write_status_bytes);
    }

    fn flush_with(&mut self, mut write: impl FnMut(&[u8]) -> io::Result<()>) {
        if !self.active {
            return;
        }
        while let Some(status) = self.pending.pop_front() {
            let Some(identity) = self.identity.as_deref() else {
                break;
            };
            let Some(bytes) = encode_status(self.provider, identity, status) else {
                continue;
            };
            if write(&bytes).is_err() {
                break;
            }
            self.last_status = Some(status);
        }
    }

    pub(crate) fn deactivate(&mut self) {
        self.active = false;
        self.last_status = None;
        self.pending.clear();
    }
}

fn valid_activity_identity(identity: &str) -> bool {
    !identity.is_empty()
        && identity.len() <= MAX_ACTIVITY_IDENTITY_BYTES
        && identity
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn encode_status(
    provider: Option<HostStatusProvider>,
    identity: &str,
    status: ActivityStatus,
) -> Option<Vec<u8>> {
    let HostStatusProvider::Herdr = provider?;
    let state = match status {
        ActivityStatus::Idle => "idle",
        ActivityStatus::Working => "working",
        ActivityStatus::Blocked => "blocked",
        ActivityStatus::Done => "done",
        ActivityStatus::Unavailable => return None,
    };
    Some(format!("\x1b]7501;state={state}:app={identity}\x1b\\").into_bytes())
}

fn write_status_bytes(bytes: &[u8]) -> io::Result<()> {
    let mut output = stdout().lock();
    output.write_all(bytes)?;
    output.flush()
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
) {
    capabilities.enhanced_modified_keys = keyboard.0;
    capabilities.distinct_ctrl_shift = keyboard.1;
    capabilities.bracketed_paste = bracketed_paste;
    capabilities.clipboard_write = CapabilityState::Unknown;
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn herdr_sink() -> HostStatusSink {
        HostStatusSink::from_vars(|name| match name {
            "HC_TERMINAL_ID" => Some("t7".into()),
            "HC_TERMINAL_SOCKET" => Some("/tmp/herdr.sock".into()),
            _ => None,
        })
    }

    #[test]
    fn herdr_activation_requires_both_child_variables() {
        assert_eq!(
            HostStatusSink::from_vars(|name| match name {
                "HC_TERMINAL_ID" => Some("t7".into()),
                _ => None,
            })
            .host_activity_capability(),
            CapabilityState::Unsupported
        );
        assert_eq!(
            HostStatusSink::from_vars(|name| match name {
                "HC_TERMINAL_SOCKET" => Some("/tmp/herdr.sock".into()),
                _ => None,
            })
            .host_activity_capability(),
            CapabilityState::Unsupported
        );
        assert_eq!(
            herdr_sink().host_activity_capability(),
            CapabilityState::Unknown
        );
    }

    #[test]
    fn identity_is_bounded_and_enables_activity_capability() {
        let mut sink = herdr_sink();
        assert!(sink.set_identity("gii"));
        assert_eq!(sink.host_activity_capability(), CapabilityState::Supported);
        assert!(!sink.set_identity(""));
        assert!(!sink.set_identity("bad:identity"));
        assert!(!sink.set_identity(&"x".repeat(MAX_ACTIVITY_IDENTITY_BYTES + 1)));
        assert_eq!(sink.host_activity_capability(), CapabilityState::Unknown);
    }

    #[test]
    fn herdr_status_uses_the_observed_wire_fixture() {
        assert_eq!(
            encode_status(
                Some(HostStatusProvider::Herdr),
                "fixture",
                ActivityStatus::Working
            )
            .unwrap(),
            b"\x1b]7501;state=working:app=fixture\x1b\\"
        );
        assert_eq!(
            encode_status(
                Some(HostStatusProvider::Herdr),
                "gii",
                ActivityStatus::Blocked
            )
            .unwrap(),
            b"\x1b]7501;state=blocked:app=gii\x1b\\"
        );
        assert_eq!(
            encode_status(Some(HostStatusProvider::Herdr), "gii", ActivityStatus::Done).unwrap(),
            b"\x1b]7501;state=done:app=gii\x1b\\"
        );
        assert_eq!(
            encode_status(Some(HostStatusProvider::Herdr), "gii", ActivityStatus::Idle).unwrap(),
            b"\x1b]7501;state=idle:app=gii\x1b\\"
        );
        assert!(encode_status(None, "gii", ActivityStatus::Working).is_none());
        assert!(encode_status(
            Some(HostStatusProvider::Herdr),
            "gii",
            ActivityStatus::Unavailable
        )
        .is_none());
    }

    #[test]
    fn status_queue_deduplicates_and_preserves_done_before_idle() {
        let mut sink = herdr_sink();
        assert!(sink.set_identity("gii"));
        sink.activate();
        let mut writes = Vec::new();

        sink.set(ActivityStatus::Working);
        sink.set(ActivityStatus::Working);
        sink.set(ActivityStatus::Done);
        sink.set(ActivityStatus::Idle);
        sink.flush_with(|bytes| {
            writes.push(bytes.to_vec());
            Ok(())
        });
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
    fn unconfigured_activity_provider_emits_nothing() {
        let mut sink = herdr_sink();
        sink.activate();
        sink.set(ActivityStatus::Working);
        let mut writes = Vec::new();
        sink.flush_with(|bytes| {
            writes.push(bytes.to_vec());
            Ok(())
        });
        assert!(writes.is_empty());
        assert_eq!(sink.host_activity_capability(), CapabilityState::Unknown);
    }

    #[test]
    fn deactivation_emits_no_clear_sequence() {
        let mut sink = herdr_sink();
        assert!(sink.set_identity("gii"));
        sink.activate();
        sink.set(ActivityStatus::Done);
        let mut writes = Vec::new();
        sink.flush_with(|bytes| {
            writes.push(bytes.to_vec());
            Ok(())
        });
        sink.deactivate();
        sink.flush_with(|bytes| {
            writes.push(bytes.to_vec());
            Ok(())
        });
        assert_eq!(writes, vec![b"\x1b]7501;state=done:app=gii\x1b\\".to_vec()]);
    }

    #[test]
    fn failed_status_write_does_not_block_later_frames() {
        let mut sink = herdr_sink();
        assert!(sink.set_identity("gii"));
        sink.activate();
        sink.set(ActivityStatus::Working);
        sink.set(ActivityStatus::Done);

        sink.flush_with(|_| Err(io::Error::other("terminal closed")));
        let mut writes = Vec::new();
        sink.flush_with(|bytes| {
            writes.push(bytes.to_vec());
            Ok(())
        });

        assert_eq!(writes, vec![b"\x1b]7501;state=done:app=gii\x1b\\".to_vec()]);
    }
}
