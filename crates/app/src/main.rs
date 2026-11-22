#![cfg_attr(windows, windows_subsystem = "windows")]

use std::ffi::OsString;

use clap::Parser;

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn should_attach_console<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let argv = std::iter::once(OsString::from("tachyon")).chain(args.into_iter().map(Into::into));
    match tachyon::Cli::try_parse_from(argv) {
        Ok(cli) => !cli.is_palette_launch(),
        Err(_) => true,
    }
}

fn main() {
    #[cfg(windows)]
    if should_attach_console(std::env::args_os().skip(1)) {
        use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};

        // Win32 accepts this constant in place of a process ID.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }

    let cli = tachyon::Cli::parse();
    let code = tachyon::run(cli);
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_launches_keep_the_parent_console_detached() {
        for args in [
            &[][..],
            &["--background"],
            &["--in", "C:\\My Folder"],
            &["--uri", "tachyon://search?q=notes"],
            &["--home", "C:\\Data"],
            &[
                "--background",
                "--home=C:\\Data",
                "--in=C:\\My Folder",
                "--uri=tachyon://search?q=notes",
            ],
        ] {
            assert!(!should_attach_console(args.iter().copied()), "{args:?}");
        }
    }

    #[test]
    fn commands_and_clap_messages_attach_the_parent_console() {
        for args in [
            &["--help"][..],
            &["-h"],
            &["--version"],
            &["-V"],
            &["--probe"],
            &["--status"],
            &["--home", "C:\\Data", "query", "notes"],
            &["--in", "C:\\Data", "--help"],
            &["--background", "--unknown"],
            &["unknown"],
            &["--in"],
            &["--uri", "--status"],
            &["--background", "--background"],
        ] {
            assert!(should_attach_console(args.iter().copied()), "{args:?}");
        }
    }
}
