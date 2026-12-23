//! Where upstream's stills of videos are made. The stills themselves are
//! shown by `inplace::previews`, where there are any: a video without one
//! answers 404, like a Nextcloud without ffmpeg.

use std::path::Path;

/// Where upstream puts a video for ffmpeg to read: on the data volume, next
/// to the folder `.thumbnails` rather than in it, because upstream stopped
/// creating that and no new installation had a still of any video.
pub fn temp_dir(thumbnails_root: &Path) -> &Path {
    thumbnails_root.parent().unwrap_or(thumbnails_root)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: the folder for the temporary copy did not exist, so
    /// ffmpeg never saw a video.
    #[test]
    fn the_folder_for_the_copy_exists_without_old_thumbnails() {
        let storage = tempfile::tempdir().unwrap();
        let dir = temp_dir(&storage.path().join(".thumbnails")).to_owned();
        assert!(tempfile::Builder::new().tempfile_in(dir).is_ok());
    }
}
