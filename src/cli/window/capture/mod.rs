mod window_capture_cli;
mod window_capture_report;

pub use window_capture_cli::WindowCaptureArgs;
pub(crate) use window_capture_cli::write_png_atomic_no_clobber;
pub use window_capture_report::WindowCaptureReport;
