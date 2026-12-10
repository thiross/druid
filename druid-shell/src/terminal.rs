// Copyright 2026 the Druid Authors
// SPDX-License-Identifier: Apache-2.0

//! Terminal-host capability and activity status types.

use std::io::{self, stdin, stdout, IsTerminal};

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

/// A process-local, best-effort semantic activity sink.
///
/// No host-status provider is enabled in this revision. Every request is a
/// silent no-op until an authoritative provider supplies activation and
/// framing semantics.
pub(crate) struct HostStatusSink;

impl HostStatusSink {
    pub(crate) fn from_environment() -> Self {
        Self
    }

    pub(crate) fn activate(&mut self) {}

    pub(crate) fn set(&mut self, _status: ActivityStatus) {}

    pub(crate) fn flush(&mut self) {}

    pub(crate) fn deactivate(&mut self) {}
}

pub(crate) fn initial_capabilities() -> TerminalCapabilities {
    TerminalCapabilities {
        host_activity: CapabilityState::Unsupported,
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

    #[test]
    fn unsupported_activity_provider_is_a_noop() {
        let mut sink = HostStatusSink::from_environment();
        sink.activate();
        sink.set(ActivityStatus::Working);
        sink.set(ActivityStatus::Done);
        sink.deactivate();

        let capabilities = initial_capabilities();
        assert_eq!(capabilities.host_activity, CapabilityState::Unsupported);
    }
}
