// Without this Windows opens a terminal window next to the app. Debug builds
// keep the console so their output stays visible.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    nexql_desktop::run(nexql_desktop::ext::Extensions::default())
}
