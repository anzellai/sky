//! `sky audit --posture` (#401). Not yet implemented.

use std::path::Path;
use std::process::ExitCode;

pub fn cmd_audit(
    _root: &Path,
    _env_file: Option<&str>,
    _policy: Option<&crate::policy::Tables>,
) -> ExitCode {
    eprintln!("sky audit --posture: not yet implemented");
    ExitCode::from(2)
}
