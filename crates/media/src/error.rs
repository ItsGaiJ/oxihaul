//! What can go wrong with a video.

/// Longest message to show.
const LONGEST: usize = 300;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// yt-dlp isn't here yet.
    #[error("The programs for video aren't there yet. Get them in the settings.")]
    NoHelpers,
    #[error("This needs FFmpeg, which isn't there yet. Get it in the settings.")]
    NoFfmpeg,
    #[error("There is no video on this page that Oxihaul can download.")]
    NothingFound,
    #[error("This video is copy-protected, so it can't be downloaded.")]
    Protected,
    #[error("This is live. It can be downloaded once it's over.")]
    Live,
    #[error("The site shows this video only to people who sign in, and Oxihaul doesn't sign in.")]
    NeedsAccount,
    #[error("The disk is full.")]
    DiskFull,
    /// The site doesn't give it now. Its next answer may be another one.
    #[error("The site refuses to give this video.")]
    Refused,
    /// Trying again may help.
    #[error("{0}")]
    Temporary(String),
    #[error("{0}")]
    Final(String),
}

/// Finds out what went wrong from what yt-dlp wrote.
pub fn from_output(errors: &[String]) -> Error {
    let last = errors
        .iter()
        .rev()
        .find_map(|line| line.strip_prefix("ERROR: "))
        .or(errors.last().map(String::as_str))
        .unwrap_or("yt-dlp stopped without saying why.");
    let lower = last.to_lowercase();
    let says = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    if says(&["drm"]) {
        return Error::Protected;
    }
    if says(&[
        "unsupported url",
        "no video formats found",
        "no media found",
    ]) {
        return Error::NothingFound;
    }
    if says(&[
        "no space left",
        "errno 28",
        "not enough space",
        "disk quota",
    ]) {
        return Error::DiskFull;
    }
    if says(&[
        "sign in",
        "log in",
        "login required",
        "logged in",
        "private video",
        "--cookies",
        "members-only",
    ]) {
        return Error::NeedsAccount;
    }
    if says(&[
        "http error 403",
        "http error 404",
        "http error 410",
        "http error 451",
    ]) {
        return Error::Refused;
    }
    let message = clean(last);
    if says(&[
        "http error 408",
        "http error 429",
        "http error 5",
        "timed out",
        "timeout",
        "connection",
        "getaddrinfo",
        "name resolution",
        "network is unreachable",
        "unreachable host",
        "incompleteread",
        "bytes read",
        "eof occurred",
        "unable to download",
        // A part of the video didn't come.
        "unable to continue",
    ]) {
        return Error::Temporary(message);
    }
    Error::Final(message)
}

/// Leaves out links, which may be private, and what only yt-dlp's own users can
/// follow.
fn clean(message: &str) -> String {
    let message = message.split("; please report").next().unwrap_or(message);
    let message = message.split(" (caused by").next().unwrap_or(message);
    let words: Vec<&str> = message
        .split_whitespace()
        .filter(|word| !word.contains("://"))
        .collect();
    let mut text: String = words
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(LONGEST)
        .collect();
    if text.is_empty() {
        text = "yt-dlp stopped without saying why.".into();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_what_went_wrong() {
        let read = |line: &str| from_output(&["WARNING: a".into(), format!("ERROR: {line}")]);
        assert_eq!(read("Unsupported URL: https://a.com/"), Error::NothingFound);
        assert_eq!(read("[a] b: This video is DRM protected"), Error::Protected);
        assert_eq!(
            read("[youtube] a: Sign in to confirm your age"),
            Error::NeedsAccount
        );
        assert_eq!(
            read("unable to write data: [Errno 28] No space left on device"),
            Error::DiskFull
        );
        assert_eq!(
            read("unable to download video data: HTTP Error 503: Busy"),
            Error::Temporary("unable to download video data: HTTP Error 503: Busy".into())
        );
        assert_eq!(
            read("unable to download video data: HTTP Error 403: Forbidden"),
            Error::Refused
        );
        assert!(matches!(
            read("fragment 1 not found, unable to continue"),
            Error::Temporary(_)
        ));
        let long = "[a] b: Broken https://a.com/?token=1 page; please report this issue on x";
        assert_eq!(read(long), Error::Final("[a] b: Broken page".into()));
        assert!(matches!(from_output(&[]), Error::Final(_)));
    }
}
