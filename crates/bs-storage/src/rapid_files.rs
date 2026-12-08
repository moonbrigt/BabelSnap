use std::path::{Path, PathBuf};

use bs_core::{
    ModelAsset,
    catalog::{RAPID_BASE_FILES, RAPID_MULTILANG, RapidOcrDownload, rapid_package},
};

pub fn rapid_file_present(directory: &Path, file: &RapidOcrDownload) -> bool {
    directory
        .join(file.file_name)
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() == file.size)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RapidOcrFiles {
    pub detector: PathBuf,
    pub classifier: PathBuf,
    pub recognizer: PathBuf,
    pub dictionary: PathBuf,
}

impl RapidOcrFiles {
    pub fn for_asset(directory: &Path, model: &ModelAsset) -> Option<Self> {
        let extension = model.provider_key == RAPID_MULTILANG;
        let manifest = if extension {
            &RAPID_BASE_FILES
        } else {
            rapid_package(&model.provider_key)?
        };
        let [detector, classifier, mut recognizer, mut dictionary] =
            manifest.map(|entry| directory.join(entry.file_name));
        if extension {
            recognizer = model.local_file_path.clone()?;
            let adjacent = recognizer.with_extension("txt");
            if !model.is_built_in && is_nonempty(&adjacent) {
                dictionary = adjacent;
            }
        }
        Some(Self {
            detector,
            classifier,
            recognizer,
            dictionary,
        })
    }

    pub fn paths(&self) -> [&Path; 4] {
        [
            &self.detector,
            &self.classifier,
            &self.recognizer,
            &self.dictionary,
        ]
    }

    pub fn all_present(&self) -> bool {
        self.paths().into_iter().all(is_nonempty)
    }
}

fn is_nonempty(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}
