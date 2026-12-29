//! Message types shared by the app, the bridge and the command line.
//!
//! A message is JSON with its length in front, as 32 bits in the computer's own
//! byte order. Firefox uses the same format.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Longest message that is accepted.
const LONGEST: usize = 1024 * 1024;

/// What other programs can ask the running app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Open the main window, or bring it to the front.
    Show,
    /// Close the main window. Downloads continue.
    Close,
    PauseAll,
    ResumeAll,
    /// Pause everything and end the app.
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Answer {
    Done,
    /// The app is about to end, so it no longer does anything else.
    Quitting,
    Failed {
        message: String,
    },
}

pub fn write(stream: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let text = serde_json::to_vec(message)?;
    if text.len() > LONGEST {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut data = (text.len() as u32).to_ne_bytes().to_vec();
    data.extend(text);
    stream.write_all(&data)?;
    stream.flush()
}

pub fn read<T: DeserializeOwned>(stream: &mut impl Read) -> io::Result<T> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_ne_bytes(length) as usize;
    if length > LONGEST {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut text = vec![0; length];
    stream.read_exact(&mut text)?;
    Ok(serde_json::from_slice(&text)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_arrive_as_they_were_sent() {
        let mut line = Vec::new();
        let failed = Answer::Failed {
            message: "é \"quoted\"".into(),
        };
        write(&mut line, &Request::PauseAll).unwrap();
        write(&mut line, &failed).unwrap();
        assert!(line[4..].starts_with(b"{\"type\":\"pause_all\"}"));
        let mut line = line.as_slice();
        assert_eq!(read::<Request>(&mut line).unwrap(), Request::PauseAll);
        assert_eq!(read::<Answer>(&mut line).unwrap(), failed);
        assert!(read::<Answer>(&mut line).is_err(), "nothing is left");
    }

    #[test]
    fn refuses_nonsense() {
        let huge = u32::MAX.to_ne_bytes();
        assert!(read::<Request>(&mut huge.as_slice()).is_err());
        let mut unknown = 14u32.to_ne_bytes().to_vec();
        unknown.extend(b"{\"type\":\"fly\"}");
        assert!(read::<Request>(&mut unknown.as_slice()).is_err());
    }
}
