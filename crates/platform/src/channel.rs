//! A private line between processes of the same user: a named pipe on Windows,
//! a Unix socket elsewhere.

use std::fmt;
use std::io::{self, Read, Write};
use std::path::Path;

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{self, GenericFilePath, ListenerOptions, Name};

use crate::system;

/// Waits for other processes to [`connect`].
pub struct Listener(local_socket::Listener);

/// One connection between two processes.
pub struct Stream(local_socket::Stream);

/// Opens the channel of the app that keeps its data in `data_dir`. Only that
/// app may call this, and only while it is sure to be alone: on macOS and Linux,
/// a second listener quietly replaces the first.
pub fn listen(data_dir: &Path) -> io::Result<Listener> {
    let options = ListenerOptions::new().name(name(data_dir)?);
    system::private(options)?.create_sync().map(Listener)
}

/// Reaches the app that keeps its data in `data_dir`. Fails if it isn't running,
/// or if another user is pretending to be it.
pub fn connect(data_dir: &Path) -> io::Result<Stream> {
    let stream = local_socket::Stream::connect(name(data_dir)?)?;
    system::check_owner(&stream)?;
    Ok(Stream(stream))
}

fn name(data_dir: &Path) -> io::Result<Name<'static>> {
    // The same folder can be written in several ways.
    let folder = data_dir.canonicalize()?;
    let mut hash = 0xCBF2_9CE4_8422_2325_u64;
    for byte in folder.as_os_str().as_encoded_bytes() {
        // FNV-1a, because programs built at different times must agree.
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01B3);
    }
    system::channel_path(&format!("{hash:016x}"))?.to_fs_name::<GenericFilePath>()
}

impl Listener {
    /// Waits for the next connection.
    pub fn accept(&self) -> io::Result<Stream> {
        self.0.accept().map(Stream)
    }
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

impl Write for Stream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl fmt::Debug for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Listener")
    }
}

impl fmt::Debug for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Stream")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn each_data_folder_has_its_own_channel() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        assert!(connect(a.path()).is_err(), "nobody listens yet");
        let listener = listen(a.path()).unwrap();
        let _other = listen(b.path()).unwrap();
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let mut stream = listener.accept().unwrap();
                let mut question = [0; 4];
                stream.read_exact(&mut question).unwrap();
                assert_eq!(&question, b"ping");
                stream.write_all(b"pong").unwrap();
            }
        });
        for folder in [a.path().to_path_buf(), a.path().join(".")] {
            let mut stream = connect(&folder).unwrap();
            stream.write_all(b"ping").unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).unwrap();
            assert_eq!(answer, "pong");
        }
        server.join().unwrap();
        assert!(connect(a.path()).is_err(), "the listener is gone");
    }
}
