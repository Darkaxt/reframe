//! The page gate, shipped as `page-gate\rundll32.exe` beside the host: the name by which the clients open a page in the
//! user's browser, first in the PATH of a thread's processes only (reframe-services' spawn_plan). A page that sells
//! something is told to reframe instead of opened (pages.rs); everything else, and a page reframe cannot be told of,
//! goes to Windows' own rundll32 as it is. Like that one it is no console program, so no window flashes.
#![cfg_attr(windows, windows_subsystem = "windows")]
#![forbid(unsafe_code)]

use std::path::Path;

use reframe_conpty::pass_on;
use reframe_services::pages;

fn main() {
    let arguments = pass_on::own_arguments();
    if let (Some(asked), Some(file)) = (
        pages::asked_for(&arguments.to_string_lossy()),
        std::env::var_os(pages::GATE_VARIABLE),
    ) {
        if pages::tell(Path::new(&file), &asked) {
            return;
        }
    }
    let code =
        pass_on::system_folder().and_then(|folder| pass_on::run_instead(&folder.join(pages::GATE_EXE), &arguments));
    std::process::exit(code.map_or(1, |code| code as i32));
}
