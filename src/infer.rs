use std::env;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::paths::Paths;

#[derive(Debug, Clone)]
pub struct LlamaStatus {
    pub binary: Option<PathBuf>,
    pub embedder: PathBuf,
    pub ready: bool,
}

pub fn find_llama_server(paths: &Paths) -> Option<PathBuf> {
    if let Some(explicit) = env::var_os("CLIPSHOT_LLAMA_SERVER").map(PathBuf::from) {
        if is_executable(&explicit) {
            return Some(explicit);
        }
    }

    for candidate in [
        paths.llama_wrapper(),
        paths.data_dir.join("llama/llama-server"),
    ] {
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }

    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join("llama-server"))
        .find(|candidate| is_executable(candidate))
}

pub fn status(paths: &Paths) -> LlamaStatus {
    let binary = find_llama_server(paths);
    let embedder = paths.embedder();
    let ready = binary.is_some() && embedder.is_file();

    LlamaStatus {
        binary,
        embedder,
        ready,
    }
}

fn is_executable(path: &Path) -> bool {
    path.metadata()
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}
