//! The standard ROM: the system software and manual every machine ships
//! with. The files live in this crate's `rom` directory.

use crate::fs::Rom;

macro_rules! rom_files {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_str!(concat!("../rom/", $path)))),*]
    };
}

const FILES: &[(&str, &str)] = rom_files![
    "boot.lisp",
    "lib/line.lisp",
    "lib/shell.lisp",
    "lib/help.lisp",
    "bin/cat.lisp",
    "bin/cd.lisp",
    "bin/clear.lisp",
    "bin/cp.lisp",
    "bin/edit.lisp",
    "bin/free.lisp",
    "bin/label.lisp",
    "bin/ls.lisp",
    "bin/lsdev.lisp",
    "bin/mkdir.lisp",
    "bin/mv.lisp",
    "bin/programs.lisp",
    "bin/ps.lisp",
    "bin/pwd.lisp",
    "bin/reboot.lisp",
    "bin/rm.lisp",
    "bin/run.lisp",
    "bin/shutdown.lisp",
    "help/contents.txt",
    "help/start.txt",
    "help/lisp.txt",
    "help/functions.txt",
    "help/files.txt",
    "help/edit.txt",
    "help/processes.txt",
    "help/devices.txt",
    "help/system.txt",
    "help/recover.txt",
];

/// A ROM with the standard system. The embedder may add files, such as
/// manual pages and libraries for its devices, before sharing it.
pub fn standard_rom() -> Rom {
    let mut rom = Rom::new();
    for (path, content) in FILES {
        rom.add(path, *content);
    }
    rom
}
