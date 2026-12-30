use crate::Id;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the database failed: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("the database was made by a newer version of Oxihaul")]
    NewerDatabase,
    #[error("the database has stopped")]
    DatabaseStopped,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("the network can't be set up: {0}")]
    Network(String),
    #[error("only http and https links work")]
    BadLink,
    #[error("the browser sent cookies or a name for itself that can't be used")]
    BadHeader,
    /// Why a server didn't give a file, as a sentence.
    #[error("{0}")]
    Refused(String),
    #[error("the checksum isn't a SHA-256 or SHA-512 value")]
    BadChecksum,
    #[error("the folder name can't be stored as text")]
    BadFolder,
    #[error("another category already has this name")]
    NameTaken,
    #[error("a category needs a name")]
    NoName,
    #[error("this isn't the name of a site")]
    BadSite,
    #[error("there's no download {0}")]
    NoSuchDownload(Id),
    #[error("download {0} is already running")]
    AlreadyRunning(Id),
    #[error("download {0} is already finished")]
    AlreadyDone(Id),
    #[error("download {0} didn't stop in time")]
    DidNotStop(Id),
}
