use std::ffi::OsStr;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

/// Find an executable `tool`, preferring a binary over an executable script.
pub fn find_tool(path: &OsStr, tool: &str) -> Option<PathBuf> {
    let mut script = None;
    for dir in std::env::split_paths(path) {
        let file = dir.join(tool);
        let Ok(meta) = file.metadata() else { continue };
        if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
            continue;
        }
        let mut prefix = [0; 2];
        if let Err(err) = std::fs::File::open(&file).and_then(|mut f| f.read_exact(&mut prefix))
            && err.kind() != ErrorKind::UnexpectedEof
        {
            continue;
        }
        if prefix != *b"#!" {
            return Some(file);
        }
        script.get_or_insert(file);
    }
    script
}

/// Link the required and optional commands from `path` into `dir`.
pub fn link_tools(dir: &Path, path: &OsStr, required: &[&str], optional: &[&str]) {
    for tool in required.iter().chain(optional) {
        let Some(found) = find_tool(path, tool) else {
            assert!(optional.contains(tool), "{tool} is not on PATH");
            continue;
        };
        let found = std::env::current_dir().unwrap().join(found);
        symlink(found, dir.join(tool)).unwrap();
    }
}
