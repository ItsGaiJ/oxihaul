//! Which files of the helper programs' releases fit this computer.

use std::env::consts::{ARCH, OS};

/// One archive, and where the program is inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HelperFile {
    pub archive: &'static str,
    pub program: &'static str,
    /// Roughly how much there is to download, to tell the user before.
    pub megabytes: u32,
}

/// `None` stands for a program that has no official release with a checksum for
/// this system. Then only a copy that the user installed can be used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HelperFiles {
    pub yt_dlp: Option<HelperFile>,
    pub ffmpeg: Option<HelperFile>,
    /// The JavaScript engine.
    pub deno: Option<HelperFile>,
}

const fn file(archive: &'static str, program: &'static str, megabytes: u32) -> Option<HelperFile> {
    Some(HelperFile {
        archive,
        program,
        megabytes,
    })
}

/// Checked in December 2026. yt-dlp comes as a folder here, because its single
/// file unpacks itself into the temporary folder each time it starts.
const TABLE: [(&str, &str, HelperFiles); 6] = [
    (
        "windows",
        "x86_64",
        HelperFiles {
            yt_dlp: file("yt-dlp_win.zip", "yt-dlp.exe", 24),
            ffmpeg: file(
                "ffmpeg-master-latest-win64-gpl-shared.zip",
                "ffmpeg.exe",
                95,
            ),
            deno: file("deno-x86_64-pc-windows-msvc.zip", "deno.exe", 44),
        },
    ),
    (
        "windows",
        "aarch64",
        HelperFiles {
            yt_dlp: file("yt-dlp_win_arm64.zip", "yt-dlp_arm64.exe", 23),
            ffmpeg: file(
                "ffmpeg-master-latest-winarm64-gpl-shared.zip",
                "ffmpeg.exe",
                67,
            ),
            deno: file("deno-aarch64-pc-windows-msvc.zip", "deno.exe", 42),
        },
    ),
    (
        "macos",
        "x86_64",
        HelperFiles {
            yt_dlp: file("yt-dlp_macos.zip", "yt-dlp_macos", 56),
            ffmpeg: None,
            deno: file("deno-x86_64-apple-darwin.zip", "deno", 44),
        },
    ),
    (
        "macos",
        "aarch64",
        HelperFiles {
            yt_dlp: file("yt-dlp_macos.zip", "yt-dlp_macos", 56),
            ffmpeg: None,
            deno: file("deno-aarch64-apple-darwin.zip", "deno", 40),
        },
    ),
    (
        "linux",
        "x86_64",
        HelperFiles {
            yt_dlp: file("yt-dlp_linux.zip", "yt-dlp_linux", 42),
            ffmpeg: file("ffmpeg-master-latest-linux64-gpl.tar.xz", "ffmpeg", 66),
            deno: file("deno-x86_64-unknown-linux-gnu.zip", "deno", 43),
        },
    ),
    (
        "linux",
        "aarch64",
        HelperFiles {
            yt_dlp: file("yt-dlp_linux_aarch64.zip", "yt-dlp_linux_aarch64", 41),
            ffmpeg: file("ffmpeg-master-latest-linuxarm64-gpl.tar.xz", "ffmpeg", 55),
            deno: file("deno-aarch64-unknown-linux-gnu.zip", "deno", 41),
        },
    ),
];

pub fn helper_files() -> HelperFiles {
    TABLE
        .iter()
        .find(|(os, arch, _)| (*os, *arch) == (OS, ARCH))
        .map(|(_, _, files)| *files)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_computer_can_get_what_it_needs() {
        let files = helper_files();
        assert!(files.yt_dlp.is_some());
        // There is no official build of FFmpeg for macOS.
        assert!(files.ffmpeg.is_some() || OS == "macos");
        for (_, _, files) in TABLE {
            for file in [files.yt_dlp, files.ffmpeg, files.deno]
                .into_iter()
                .flatten()
            {
                assert!(file.archive.ends_with(".zip") || file.archive.ends_with(".tar.xz"));
                assert!((10..200).contains(&file.megabytes), "{}", file.archive);
            }
        }
    }
}
