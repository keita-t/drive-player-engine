//! Media in local files.

use std::{
    fs::File,
    io,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use crate::media::{ByteOrigin, ByteSource};

/// A media file the process can open itself.
#[derive(Clone, Debug)]
pub struct LocalFile(pub PathBuf);

impl ByteOrigin for LocalFile {
    fn source(&self) -> Arc<dyn ByteSource> {
        Arc::new(OpenFile { path: self.0.clone(), file: OnceLock::new() })
    }
}

struct OpenFile {
    path: PathBuf,
    file: OnceLock<File>,
}

impl ByteSource for OpenFile {
    fn open(&self) -> io::Result<u64> {
        let file = File::open(&self.path)?;
        let size = file.metadata()?.len();
        let _ = self.file.set(file);
        Ok(size)
    }

    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        let file = self.file.get().ok_or(io::ErrorKind::NotConnected)?;
        #[cfg(unix)]
        return std::os::unix::fs::FileExt::read_at(file, buffer, position);
        #[cfg(windows)]
        return std::os::windows::fs::FileExt::seek_read(file, buffer, position);
    }
}
