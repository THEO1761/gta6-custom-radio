//! Audio file extension filtering and tag metadata extraction with filename fallback.

use std::path::{Path, PathBuf};

use lofty::config::ParseOptions;
use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use lofty::tag::Accessor;

const SUPPORTED_EXTENSIONS: [&str; 7] = ["mp3", "flac", "wav", "ogg", "m4a", "aac", "opus"];

/// Display metadata extracted from an audio track's tags or filename.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrackMeta {
    pub title: String,
    pub artist: String,
}

/// Discovered audio file path paired with its resolved metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackEntry {
    pub path: PathBuf,
    pub meta: TrackMeta,
}

/// Returns `true` when `path` has a supported audio extension (case-insensitive).
pub fn is_supported_audio(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SUPPORTED_EXTENSIONS
        .iter()
        .any(|supported| ext.eq_ignore_ascii_case(supported))
}

/// Reads title and artist tags via `lofty`, falling back to `Artist - Title` or filename stem.
pub fn read_track_meta(path: &Path) -> TrackMeta {
    let fallback = fallback_from_filename(path);
    let Some((tag_title, tag_artist)) = read_tags_via_lofty(path) else {
        return fallback;
    };

    TrackMeta {
        title: tag_title.unwrap_or(fallback.title),
        artist: tag_artist.unwrap_or(fallback.artist),
    }
}

fn read_tags_via_lofty(path: &Path) -> Option<(Option<String>, Option<String>)> {
    let options = ParseOptions::new()
        .read_properties(false)
        .read_cover_art(false);
    let tagged_file = Probe::open(path).ok()?.options(options).read().ok()?;
    let tag = tagged_file
        .primary_tag()
        .or_else(|| tagged_file.first_tag())?;

    let title = tag.title().and_then(|s| clean_tag_text(&s));
    let artist = tag.artist().and_then(|s| clean_tag_text(&s));
    Some((title, artist))
}

fn clean_tag_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn fallback_from_filename(path: &Path) -> TrackMeta {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim();

    if let Some((artist, title)) = stem.split_once(" - ") {
        let artist = artist.trim();
        let title = title.trim();
        if !artist.is_empty() && !title.is_empty() {
            return TrackMeta {
                title: title.to_owned(),
                artist: artist.to_owned(),
            };
        }
    }

    TrackMeta {
        title: stem.to_owned(),
        artist: String::new(),
    }
}
