use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

/// Identity only. No window ownership, retained handle or focus changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PasteTarget {
    window: usize,
    process: u32,
    thread: u32,
}

impl PasteTarget {
    pub(super) fn current() -> Option<Self> {
        // SAFETY: the query borrows the current foreground window.
        let window = unsafe { GetForegroundWindow() };
        if window.is_invalid() {
            return None;
        }
        let mut process = 0;
        // SAFETY: the out parameter is live. A disappearing window returns zero.
        let thread = unsafe { GetWindowThreadProcessId(window, Some(&raw mut process)) };
        (thread != 0 && process != 0).then_some(Self {
            window: window.0.addr(),
            process,
            thread,
        })
    }

    pub(super) fn matches(self, current: Option<Self>) -> bool {
        current == Some(self)
    }

    pub(super) fn is_studio(self) -> bool {
        self.process == std::process::id()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_paste_rejects_a_switched_or_replaced_window() {
        let target = PasteTarget {
            window: 1,
            process: 2,
            thread: 3,
        };
        assert!(target.matches(Some(target)));
        assert!(!target.matches(None));
        assert!(!target.matches(Some(PasteTarget {
            window: 4,
            ..target
        })));
        assert!(!target.matches(Some(PasteTarget {
            process: 5,
            ..target
        })));
        assert!(!target.matches(Some(PasteTarget {
            thread: 6,
            ..target
        })));
    }
}
