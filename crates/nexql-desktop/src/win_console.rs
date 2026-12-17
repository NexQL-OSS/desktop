//! Console handling for the release build on Windows, which is a GUI program
//! (`windows_subsystem = "windows"`) and so has no console of its own. The
//! functions do nothing on other systems.

/// Connects to the terminal the program was started from, if any, so
/// `--doctor` and the other command-line modes can print to it.
pub fn attach_parent() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AttachConsole(process_id: u32) -> i32;
        }
        const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
        // SAFETY: takes no pointers. It fails harmlessly when there is no
        // parent console or one is already attached.
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// Stops a command-line child process from opening its own console window.
pub fn hide_window(command: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Lets the running app bring its window to the front, which Windows only
/// allows to the program the person just started.
pub fn let_others_take_focus() {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn AllowSetForegroundWindow(process_id: u32) -> i32;
        }
        const ASFW_ANY: u32 = u32::MAX;
        // SAFETY: takes no pointers, and failing changes nothing.
        unsafe {
            AllowSetForegroundWindow(ASFW_ANY);
        }
    }
}
