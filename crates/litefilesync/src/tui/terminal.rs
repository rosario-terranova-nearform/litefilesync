use std::io;

use crossterm::{cursor, execute, terminal};

pub(super) trait TerminalOps {
    fn enable_raw_mode(&mut self) -> io::Result<()>;
    fn disable_raw_mode(&mut self) -> io::Result<()>;
    fn enter_alternate_screen(&mut self) -> io::Result<()>;
    fn leave_alternate_screen(&mut self) -> io::Result<()>;
    fn show_cursor(&mut self) -> io::Result<()>;
}

pub(super) struct CrosstermOps;

impl TerminalOps for CrosstermOps {
    fn enable_raw_mode(&mut self) -> io::Result<()> {
        terminal::enable_raw_mode()
    }

    fn disable_raw_mode(&mut self) -> io::Result<()> {
        terminal::disable_raw_mode()
    }

    fn enter_alternate_screen(&mut self) -> io::Result<()> {
        execute!(io::stdout(), terminal::EnterAlternateScreen)
    }

    fn leave_alternate_screen(&mut self) -> io::Result<()> {
        execute!(io::stdout(), terminal::LeaveAlternateScreen)
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        execute!(io::stdout(), cursor::Show)
    }
}

/// Restores every terminal state changed by setup, including after partial errors.
pub struct TerminalGuard<O: TerminalOps = CrosstermOps> {
    ops: O,
    raw_mode: bool,
    alternate_screen: bool,
    restored: bool,
}

impl TerminalGuard<CrosstermOps> {
    pub fn enter() -> io::Result<Self> {
        Self::new(CrosstermOps)
    }
}

impl<O: TerminalOps> TerminalGuard<O> {
    fn new(mut ops: O) -> io::Result<Self> {
        ops.enable_raw_mode()?;
        let mut guard = Self {
            ops,
            raw_mode: true,
            alternate_screen: false,
            restored: false,
        };
        guard.ops.enter_alternate_screen()?;
        guard.alternate_screen = true;
        Ok(guard)
    }

    /// Attempts every restoration step and returns the first error, if any.
    pub fn restore(&mut self) -> io::Result<()> {
        if self.restored {
            return Ok(());
        }
        self.restored = true;
        let mut first_error = None;
        if self.alternate_screen {
            self.alternate_screen = false;
            if let Err(error) = self.ops.leave_alternate_screen() {
                first_error = Some(error);
            }
            if let Err(error) = self.ops.show_cursor() {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        if self.raw_mode {
            self.raw_mode = false;
            if let Err(error) = self.ops.disable_raw_mode() {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl<O: TerminalOps> Drop for TerminalGuard<O> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[derive(Clone, Debug, Eq, PartialEq)]
    enum Operation {
        EnableRaw,
        DisableRaw,
        Enter,
        Leave,
        Show,
    }

    #[derive(Clone)]
    struct MockOps {
        operations: Rc<RefCell<Vec<Operation>>>,
        fail_enter: bool,
        fail_leave: bool,
    }

    impl TerminalOps for MockOps {
        fn enable_raw_mode(&mut self) -> io::Result<()> {
            self.operations.borrow_mut().push(Operation::EnableRaw);
            Ok(())
        }

        fn disable_raw_mode(&mut self) -> io::Result<()> {
            self.operations.borrow_mut().push(Operation::DisableRaw);
            Ok(())
        }

        fn enter_alternate_screen(&mut self) -> io::Result<()> {
            self.operations.borrow_mut().push(Operation::Enter);
            if self.fail_enter {
                Err(io::Error::other("injected enter failure"))
            } else {
                Ok(())
            }
        }

        fn leave_alternate_screen(&mut self) -> io::Result<()> {
            self.operations.borrow_mut().push(Operation::Leave);
            if self.fail_leave {
                Err(io::Error::other("injected leave failure"))
            } else {
                Ok(())
            }
        }

        fn show_cursor(&mut self) -> io::Result<()> {
            self.operations.borrow_mut().push(Operation::Show);
            Ok(())
        }
    }

    fn mock(fail_enter: bool, fail_leave: bool) -> (MockOps, Rc<RefCell<Vec<Operation>>>) {
        let operations = Rc::new(RefCell::new(Vec::new()));
        (
            MockOps {
                operations: operations.clone(),
                fail_enter,
                fail_leave,
            },
            operations,
        )
    }

    #[test]
    fn normal_drop_restores_terminal_exactly_once() {
        let (ops, operations) = mock(false, false);
        let mut guard = TerminalGuard::new(ops).unwrap();
        guard.restore().unwrap();
        drop(guard);
        assert_eq!(
            operations.borrow().as_slice(),
            [
                Operation::EnableRaw,
                Operation::Enter,
                Operation::Leave,
                Operation::Show,
                Operation::DisableRaw,
            ]
        );
    }

    #[test]
    fn application_error_still_restores_terminal() {
        let (ops, operations) = mock(false, false);
        let result: io::Result<()> = (|| {
            let _guard = TerminalGuard::new(ops)?;
            Err(io::Error::other("injected application failure"))
        })();
        assert!(result.is_err());
        assert_eq!(
            operations.borrow().as_slice(),
            [
                Operation::EnableRaw,
                Operation::Enter,
                Operation::Leave,
                Operation::Show,
                Operation::DisableRaw,
            ]
        );
    }

    #[test]
    fn partial_setup_failure_disables_raw_mode() {
        let (ops, operations) = mock(true, false);
        assert!(TerminalGuard::new(ops).is_err());
        assert_eq!(
            operations.borrow().as_slice(),
            [
                Operation::EnableRaw,
                Operation::Enter,
                Operation::DisableRaw
            ]
        );
    }

    #[test]
    fn restoration_attempts_raw_mode_after_an_alternate_screen_error() {
        let (ops, operations) = mock(false, true);
        let mut guard = TerminalGuard::new(ops).unwrap();
        assert!(guard.restore().is_err());
        assert_eq!(
            operations.borrow().as_slice(),
            [
                Operation::EnableRaw,
                Operation::Enter,
                Operation::Leave,
                Operation::Show,
                Operation::DisableRaw,
            ]
        );
    }
}
