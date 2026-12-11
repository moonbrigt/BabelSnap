use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use tempfile::NamedTempFile;

use crate::{StorageError, settings_store::stage_file};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownExport {
    pub created_at_utc_ms: i64,
    pub source_language: String,
    pub target_language: String,
    pub model_name: String,
    pub source_text: String,
    pub translated_text: String,
}

pub struct ResultExportService;

impl ResultExportService {
    pub fn save_markdown(
        results_dir: &Path,
        export: &MarkdownExport,
    ) -> Result<PathBuf, StorageError> {
        let timestamp = DateTime::<Utc>::from_timestamp_millis(export.created_at_utc_ms)
            .ok_or(StorageError::InvalidExportTimestamp)?;
        let source_hint = sanitize_result_stem(&export.source_text, 32);
        let stem = format!("{}-翻译-{source_hint}", timestamp.format("%Y%m%d-%H%M%S"));
        let markdown = format!(
            "# 翻译结果\n\n- 时间：{}\n- 语言：{} → {}\n- 翻译模型：{}\n\n## 原文\n\n{}\n\n## 译文\n\n{}\n",
            timestamp.to_rfc3339(),
            single_line(&export.source_language),
            single_line(&export.target_language),
            single_line(&export.model_name),
            export.source_text,
            export.translated_text,
        );
        Self::save_binary(results_dir, &stem, "md", markdown.as_bytes())
    }

    /// Stream large capture results into the same atomic, collision-safe export path.
    pub fn save_png(
        results_dir: &Path,
        stem: &str,
        write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    ) -> Result<PathBuf, StorageError> {
        Self::save_staged(
            results_dir,
            stem,
            "png",
            || false,
            || {
                fs::create_dir_all(results_dir)?;
                let mut file = NamedTempFile::new_in(results_dir)?;
                write(file.as_file_mut())?;
                file.as_file().sync_all()?;
                Ok(file)
            },
        )
    }

    /// Publish only a completely encoded PNG, even when replacing an existing file.
    pub fn save_png_as(
        path: &Path,
        write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    ) -> Result<(), StorageError> {
        let directory = path
            .parent()
            .filter(|_| path.is_absolute())
            .ok_or(StorageError::InvalidExportPath)?;
        let mut staged = NamedTempFile::new_in(directory)?;
        write(staged.as_file_mut())?;
        staged.as_file().sync_all()?;
        staged.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    pub fn save_binary(
        results_dir: &Path,
        stem: &str,
        extension: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, StorageError> {
        Self::save_staged(
            results_dir,
            stem,
            extension,
            || false,
            || stage_file(results_dir, bytes),
        )
    }

    pub fn save_file(
        results_dir: &Path,
        stem: &str,
        extension: &str,
        source: &Path,
        cancelled: impl Fn() -> bool,
    ) -> Result<PathBuf, StorageError> {
        Self::save_staged(results_dir, stem, extension, &cancelled, || {
            fs::create_dir_all(results_dir)?;
            let mut staged = NamedTempFile::new_in(results_dir)?;
            let mut source = fs::File::open(source)?;
            let mut buffer = [0; 64 * 1024];
            loop {
                check_export_cancelled(&cancelled)?;
                let size = source.read(&mut buffer)?;
                if size == 0 {
                    break;
                }
                staged.write_all(&buffer[..size])?;
            }
            staged.as_file().sync_all()?;
            Ok(staged)
        })
    }

    fn save_staged(
        results_dir: &Path,
        stem: &str,
        extension: &str,
        cancelled: impl Fn() -> bool,
        stage: impl FnOnce() -> io::Result<NamedTempFile>,
    ) -> Result<PathBuf, StorageError> {
        if !results_dir.is_absolute() || invalid_component(stem) || invalid_component(extension) {
            return Err(StorageError::InvalidExportPath);
        }
        let extension = extension.strip_prefix('.').unwrap_or(extension);
        if extension.is_empty()
            || extension.ends_with('.')
            || !extension
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        {
            return Err(StorageError::InvalidExportPath);
        }
        let stem = sanitize_result_stem(stem, 48);
        let mut staged = stage()?;
        for index in 0u64.. {
            check_export_cancelled(&cancelled)?;
            let name = if index == 0 {
                format!("{stem}.{extension}")
            } else {
                format!("{stem}-{index}.{extension}")
            };
            let destination = results_dir.join(name);
            match staged.persist_noclobber(&destination) {
                Ok(_) => return Ok(destination),
                Err(error)
                    if error.error.kind() == io::ErrorKind::AlreadyExists
                        || fs::symlink_metadata(&destination).is_ok() =>
                {
                    staged = error.file;
                }
                Err(error) => return Err(error.error.into()),
            }
        }
        unreachable!("the destination suffix range cannot be exhausted")
    }
}

fn check_export_cancelled(cancelled: impl Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

fn invalid_component(component: &str) -> bool {
    component.trim().is_empty()
        || component.contains(['/', '\\', '\0', ':'])
        || component.contains("..")
        || component.trim() == "."
}

pub fn sanitize_result_stem(stem: &str, max_chars: usize) -> String {
    let mut name: String = stem
        .trim()
        .chars()
        .take(max_chars)
        .map(|ch| {
            if ch.is_control() || "<>:\"/\\|?*.".contains(ch) {
                '_'
            } else {
                ch
            }
        })
        .collect();
    name.truncate(name.trim_end().len());
    if name.is_empty() {
        return "result".into();
    }
    let uppercase = name.to_ascii_uppercase();
    if matches!(uppercase.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || uppercase
            .strip_prefix("COM")
            .or_else(|| uppercase.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
    {
        name.insert(0, '_');
    }
    name
}

fn single_line(value: &str) -> String {
    value.lines().collect::<Vec<_>>().join(" ")
}
