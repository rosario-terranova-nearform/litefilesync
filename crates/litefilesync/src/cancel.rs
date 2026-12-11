use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use litefilesync_core::{ExecutionCancellation, ScanCancellation};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static SCAN_CANCELLATION: OnceLock<ScanCancellation> = OnceLock::new();
static EXECUTION_CANCELLATION: OnceLock<ExecutionCancellation> = OnceLock::new();

pub fn install_handler() -> Result<(), ctrlc::Error> {
    ctrlc::set_handler(request_interrupt)
}

pub fn is_interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

pub fn scan_cancellation() -> ScanCancellation {
    let cancellation = SCAN_CANCELLATION.get_or_init(ScanCancellation::new);
    if is_interrupted() {
        cancellation.cancel();
    }
    cancellation.clone()
}

pub fn execution_cancellation() -> ExecutionCancellation {
    let cancellation = EXECUTION_CANCELLATION.get_or_init(ExecutionCancellation::new);
    if is_interrupted() {
        cancellation.cancel();
    }
    cancellation.clone()
}

pub fn request_interrupt() {
    INTERRUPTED.store(true, Ordering::SeqCst);
    if let Some(cancellation) = SCAN_CANCELLATION.get() {
        cancellation.cancel();
    }
    if let Some(cancellation) = EXECUTION_CANCELLATION.get() {
        cancellation.cancel();
    }
}
