use std::process::ExitCode;

fn main() -> ExitCode {
    nexql_desktop::run(nexql_desktop::ext::Extensions::default())
}
