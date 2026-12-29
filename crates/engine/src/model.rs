//! What a download is.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use crate::Error;

pub type Id = i64;

/// Declares an enum that is stored in the database by name.
macro_rules! stored_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $variant:ident = $text:literal,)* }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($(#[$doc])* $variant,)* }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text,)* }
            }

            pub(crate) fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some(Self::$variant),)* _ => None }
            }

            #[cfg(test)]
            const ALL: &[Self] = &[$(Self::$variant,)*];
        }
    };
}

stored_enum! {
    State {
        Queued = "queued",
        Connecting = "connecting",
        Downloading = "downloading",
        Finishing = "finishing",
        Done = "done",
        Paused = "paused",
        WaitingToRetry = "waiting_to_retry",
        LinkExpired = "link_expired",
        Failed = "failed",
    }
}

impl State {
    /// Whether something is happening, as opposed to waiting for the user.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Connecting | Self::Downloading | Self::Finishing | Self::WaitingToRetry
        )
    }
}

stored_enum! {
    /// Why a download stopped, when it wasn't the user's choice.
    Problem {
        /// The file on the server is different now, or can't be continued.
        /// Starting over needs the user's permission.
        Changed = "changed",
        /// The unfinished file on this computer is missing or damaged.
        Damaged = "damaged",
        DiskFull = "disk_full",
        /// The finished file doesn't match the given checksum.
        Checksum = "checksum",
        /// The connection kept failing.
        Network = "network",
        /// The server refused in a way that trying again won't solve.
        Server = "server",
        /// Reading or writing on this computer failed.
        File = "file",
        /// Oxihaul was closed or crashed during the download.
        Interrupted = "interrupted",
    }
}

/// The cookies for one link, as a browser would send them: `a=1; b=2`.
#[derive(Clone, PartialEq, Eq)]
pub struct Cookies(pub(crate) String);

impl Cookies {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }
}

/// They are as good as a password, so they never end up in a log.
impl fmt::Debug for Cookies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Cookies")
    }
}

/// What to download.
#[derive(Clone, Debug)]
pub struct NewDownload {
    pub url: String,
    /// The page the link was found on.
    pub page_url: Option<String>,
    /// Sent only to the site of `url`, and forgotten when the download is done.
    pub cookies: Option<Cookies>,
    /// How the browser introduces itself to servers.
    pub user_agent: Option<String>,
    pub folder: PathBuf,
    /// Used instead of the name the server gives.
    pub file_name: Option<String>,
    pub checksum: Option<Checksum>,
    /// Bytes per second.
    pub speed_limit: Option<u64>,
    /// Most connections for this download.
    pub connections: Option<u32>,
}

impl NewDownload {
    pub fn new(url: impl Into<String>, folder: impl Into<PathBuf>) -> Self {
        Self {
            url: url.into(),
            page_url: None,
            cookies: None,
            user_agent: None,
            folder: folder.into(),
            file_name: None,
            checksum: None,
            speed_limit: None,
            connections: None,
        }
    }
}

/// What a server says about a link before anything is downloaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    /// The final name can get a number, if the folder already has this one.
    pub file_name: String,
    pub size: Option<u64>,
}

stored_enum! {
    /// Which colours the windows have.
    #[derive(Default)]
    Appearance {
        /// Whatever the rest of the system uses.
        #[default]
        System = "system",
        Light = "light",
        Dark = "dark",
    }
}

/// What the user chose in the settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// Where files go. `None` means the system's own download folder.
    pub folder: Option<PathBuf>,
    /// Download new links right away instead of asking first.
    pub start_without_asking: bool,
    pub appearance: Appearance,
}

/// A download as stored in the database.
#[derive(Clone, Debug)]
pub struct Download {
    pub id: Id,
    pub url: String,
    pub page_url: Option<String>,
    pub folder: PathBuf,
    /// Where the file goes once it is finished, if not to `folder`.
    pub(crate) move_to: Option<PathBuf>,
    pub wanted_name: Option<String>,
    /// Known once the server has answered.
    pub file_name: Option<String>,
    pub(crate) part_name: Option<String>,
    pub size: Option<u64>,
    /// Bytes safely on disk.
    pub written: u64,
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
    /// Whether the server can continue a partial download.
    pub resumable: bool,
    pub state: State,
    pub problem: Option<Problem>,
    /// Explains the problem, for the user.
    pub message: Option<String>,
    /// Something the user should know although the download works.
    pub warning: Option<String>,
    pub checksum: Option<Checksum>,
    pub speed_limit: Option<u64>,
    pub connections: Option<u32>,
    /// Seconds since 1970.
    pub created_at: i64,
    pub finished_at: Option<i64>,
}

impl Download {
    pub fn path(&self) -> Option<PathBuf> {
        Some(self.folder.join(self.file_name.as_ref()?))
    }

    pub(crate) fn part_path(&self) -> Option<PathBuf> {
        Some(self.folder.join(self.part_name.as_ref()?))
    }
}

/// How a running download is doing.
#[derive(Clone, Debug)]
pub struct Progress {
    pub state: State,
    /// Bytes received, including those not yet safely on disk.
    pub received: u64,
    pub size: Option<u64>,
    pub file_name: Option<String>,
    pub problem: Option<Problem>,
    pub message: Option<String>,
    pub warning: Option<String>,
    /// Nothing more will happen until the download is started again.
    pub ended: bool,
}

/// An expected SHA-256 or SHA-512 value.
#[derive(Clone, PartialEq, Eq)]
pub struct Checksum {
    pub(crate) kind: ChecksumKind,
    pub(crate) hex: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChecksumKind {
    Sha256,
    Sha512,
}

impl FromStr for Checksum {
    type Err = Error;

    /// Reads `sha256:…`, `sha512:…`, or just the digits.
    fn from_str(text: &str) -> Result<Self, Error> {
        let (name, hex) = match text.trim().split_once([':', '=']) {
            Some((name, hex)) => (Some(name.trim().to_ascii_lowercase()), hex.trim()),
            None => (None, text.trim()),
        };
        let kind = match hex.len() {
            64 => ChecksumKind::Sha256,
            128 => ChecksumKind::Sha512,
            _ => return Err(Error::BadChecksum),
        };
        let name_fits = match name.as_deref() {
            None => true,
            Some("sha256" | "sha-256") => kind == ChecksumKind::Sha256,
            Some("sha512" | "sha-512") => kind == ChecksumKind::Sha512,
            Some(_) => false,
        };
        if !name_fits || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::BadChecksum);
        }
        Ok(Self {
            kind,
            hex: hex.to_ascii_lowercase(),
        })
    }
}

impl fmt::Display for Checksum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            ChecksumKind::Sha256 => "sha256",
            ChecksumKind::Sha512 => "sha512",
        };
        write!(f, "{kind}:{}", self.hex)
    }
}

impl fmt::Debug for Checksum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_names_can_be_read_back() {
        for &state in State::ALL {
            assert_eq!(State::parse(state.as_str()), Some(state));
        }
        for &appearance in Appearance::ALL {
            assert_eq!(Appearance::parse(appearance.as_str()), Some(appearance));
        }
        for &problem in Problem::ALL {
            assert_eq!(Problem::parse(problem.as_str()), Some(problem));
        }
    }

    #[test]
    fn reads_checksums() {
        let hex = "AB".repeat(32);
        let checksum: Checksum = hex.parse().unwrap();
        assert_eq!(checksum.to_string(), format!("sha256:{}", "ab".repeat(32)));
        assert_eq!(
            format!("SHA256:{hex}").parse::<Checksum>().unwrap(),
            checksum
        );
        assert_eq!(checksum.to_string().parse::<Checksum>().unwrap(), checksum);
        assert!("cd".repeat(64).parse::<Checksum>().is_ok());
        for bad in [
            "",
            "sha256:12",
            &format!("sha512:{hex}"),
            &format!("md5:{hex}"),
            &"zz".repeat(32),
        ] {
            assert!(bad.parse::<Checksum>().is_err(), "{bad}");
        }
    }
}
