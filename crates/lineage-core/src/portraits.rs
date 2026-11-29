//! Portable, local-only portrait attachments. Tree JSON stores references;
//! a per-document session stages new images and resolves historical assets.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};
use thiserror::Error;
use uuid::Uuid;

use crate::file::{save_with_assets, write_atomic_new, FileError, SaveReport};
use crate::history::History;
use crate::model::{PersonId, TreeDocument, TreeError};

pub const MAX_PORTRAIT_EDGE: u32 = 256;
const MAX_INPUT_EDGE: u32 = 8192;
const MAX_INPUT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_THUMBNAIL_BYTES: u64 = 512 * 1024;
const STAGED_FOLDER: &str = "unsaved.portraits";

#[derive(Debug, Error)]
pub enum PortraitError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Image(#[from] image::ImageError),
    #[error("{0}")]
    Person(#[from] TreeError),
    #[error("choose a PNG or JPEG image")]
    UnsupportedFormat,
}

/// Session storage. Replacements get fresh names: undo, redo and `.bak`
/// files must never resolve an old reference to the replacement image.
#[derive(Default)]
pub struct PortraitStore {
    original_tree: Option<PathBuf>,
    staged: HashMap<String, Vec<u8>>,
    // Saved paths override the original tree for relocated/new references.
    // Historical-only assets aren't copied until they are restored and saved.
    saved: HashMap<String, PathBuf>,
}

enum CopySource<'a> {
    Staged(&'a [u8]),
    Sidecar(PathBuf),
}

impl PortraitStore {
    pub fn new(tree: Option<&Path>) -> Self {
        Self {
            original_tree: tree.map(Path::to_path_buf),
            ..Self::default()
        }
    }

    /// Normalizes an image to an oriented RGBA PNG, with no source metadata,
    /// and stages it in memory. The caller records the tree mutation in history.
    pub fn attach(
        &mut self,
        doc: &mut TreeDocument,
        id: PersonId,
        source: &Path,
    ) -> Result<(), PortraitError> {
        if !fs::metadata(source)?.is_file() {
            return Err(
                io::Error::new(io::ErrorKind::InvalidInput, "choose a regular image file").into(),
            );
        }
        let bytes = read_bounded(source, MAX_INPUT_BYTES)?;
        let format = image::guess_format(&bytes).map_err(|_| PortraitError::UnsupportedFormat)?;
        if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
            return Err(PortraitError::UnsupportedFormat);
        }
        let image = decode(&bytes, format, MAX_INPUT_EDGE)?;
        let image = if image.width().max(image.height()) > MAX_PORTRAIT_EDGE {
            image.thumbnail(MAX_PORTRAIT_EDGE, MAX_PORTRAIT_EDGE)
        } else {
            image
        };
        let mut png = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(image.into_rgba8()).write_to(&mut png, ImageFormat::Png)?;
        let reference = format!("{STAGED_FOLDER}/{}-{}.png", id.0, Uuid::new_v4());
        doc.set_portrait(id, Some(reference.clone()))?;
        self.staged.insert(reference, png.into_inner());
        Ok(())
    }

    /// Invalid, missing or corrupt assets are equivalent for display. Opening
    /// a tree never attempts to read its images.
    pub fn thumbnail(&self, reference: &str) -> Option<RgbaImage> {
        if let Some(bytes) = self.staged.get(reference) {
            return decode_thumbnail(bytes);
        }
        read_thumbnail(&self.location(reference)?).map(|(_, image)| image)
    }

    /// Releases staged bytes that are no longer needed by the current tree or
    /// any undo/redo snapshot. Returns their keys so the UI can evict textures.
    pub fn prune_staged(&mut self, doc: &TreeDocument, history: &History) -> Vec<String> {
        if self.staged.is_empty() {
            return Vec::new();
        }
        let mut reachable = HashSet::new();
        'snapshots: for snapshot in std::iter::once(doc).chain(history.snapshots()) {
            for reference in snapshot.people().filter_map(|p| p.portrait.as_deref()) {
                if self.staged.contains_key(reference) {
                    reachable.insert(reference);
                    if reachable.len() == self.staged.len() {
                        break 'snapshots;
                    }
                }
            }
        }
        let mut removed = Vec::new();
        self.staged.retain(|reference, _| {
            if reachable.contains(reference.as_str()) {
                true
            } else {
                removed.push(reference.clone());
                false
            }
        });
        removed
    }

    fn location(&self, reference: &str) -> Option<PathBuf> {
        self.saved.get(reference).cloned().or_else(|| {
            let tree = self.original_tree.as_deref()?;
            let dir = sidecar_dir(tree).ok()?;
            let (folder, file) = reference.rsplit_once('/')?;
            (dir.file_name()?.to_str()? == folder && valid_filename(file)).then(|| dir.join(file))
        })
    }

    /// Writes only current references and commits their new locations after
    /// the tree file is saved. The returned mapping also applies to undo/redo
    /// snapshots. Missing/corrupt assets stay linked but need re-linking.
    pub fn save(
        &mut self,
        doc: &mut TreeDocument,
        path: &Path,
    ) -> Result<(SaveReport, BTreeMap<String, String>), FileError> {
        let mut remap = BTreeMap::new();
        let mut locations = HashMap::new();
        let mut copies = Vec::new();
        for reference in doc.people().filter_map(|person| person.portrait.as_ref()) {
            if remap.contains_key(reference) {
                continue;
            }
            let staged = self.staged.get(reference);
            let source = self.location(reference);
            // Keep unrecognized references as-is; never use them to fetch
            // files or to construct destination paths.
            if staged.is_none() && source.is_none() {
                continue;
            }
            let dir = sidecar_dir(path)?;
            let folder = dir.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "portrait folder name is not UTF-8",
                )
            })?;
            let (_, file) = reference.rsplit_once('/').expect("validated reference");
            let target = dir.join(file);
            let new_reference = format!("{folder}/{file}");
            if let Some(bytes) = staged {
                copies.push((target.clone(), CopySource::Staged(bytes)));
            } else if let Some(source) = source.filter(|source| *source != target) {
                copies.push((target.clone(), CopySource::Sidecar(source)));
            }
            locations.insert(new_reference.clone(), target);
            remap.insert(reference.clone(), new_reference);
        }

        let mut saved = doc.clone();
        saved.remap_portraits(&remap);
        let report = save_with_assets(&saved, path, || {
            for (target, source) in copies {
                match source {
                    CopySource::Staged(bytes) => write_thumbnail(&target, bytes)?,
                    CopySource::Sidecar(source) => {
                        if let Some((bytes, _)) = read_thumbnail(&source) {
                            write_thumbnail(&target, &bytes)?;
                        } else if target.symlink_metadata().is_ok() {
                            // A broken asset in an alternate spelling of
                            // the same directory is still the same asset.
                            let same_directory = fs::canonicalize(source.parent().unwrap())
                                .ok()
                                .zip(fs::canonicalize(target.parent().unwrap()).ok())
                                .is_some_and(|(a, b)| a == b);
                            if !same_directory {
                                // Never link to an unrelated existing file.
                                return Err(asset_collision(&target));
                            }
                        }
                    }
                }
            }
            Ok(())
        })?;
        *doc = saved;
        self.saved.extend(locations);
        self.staged
            .retain(|reference, _| !remap.contains_key(reference));
        Ok((report, remap))
    }
}

fn sidecar_dir(tree: &Path) -> io::Result<PathBuf> {
    let mut stem = tree
        .file_stem()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "tree has no file name"))?
        .to_os_string();
    stem.push(".portraits");
    Ok(tree.with_file_name(stem))
}

fn valid_filename(file: &str) -> bool {
    file.strip_suffix(".png").is_some_and(|stem| {
        !stem.is_empty()
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

fn read_bounded(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "image file is too large",
        ));
    }
    Ok(bytes)
}

fn decode(bytes: &[u8], format: ImageFormat, max_edge: u32) -> image::ImageResult<DynamicImage> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_edge);
    limits.max_image_height = Some(max_edge);
    limits.max_alloc = Some(128 * 1024 * 1024);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn decode_thumbnail(bytes: &[u8]) -> Option<RgbaImage> {
    Some(
        decode(bytes, ImageFormat::Png, MAX_PORTRAIT_EDGE)
            .ok()?
            .into_rgba8(),
    )
}

fn read_thumbnail(path: &Path) -> Option<(Vec<u8>, RgbaImage)> {
    // Do not resolve links outside the sidecar or open device/FIFO files.
    if !path.parent()?.symlink_metadata().ok()?.is_dir() || !path.symlink_metadata().ok()?.is_file()
    {
        return None;
    }
    let bytes = read_bounded(path, MAX_THUMBNAIL_BYTES).ok()?;
    let image = decode_thumbnail(&bytes)?;
    Some((bytes, image))
}

fn asset_collision(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "portrait destination {} already exists with different contents",
            path.display()
        ),
    )
}

fn write_thumbnail(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().expect("sidecar file has a parent");
    match fs::create_dir(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.symlink_metadata()?.is_dir() => {}
        Err(e) => return Err(e),
    }
    if write_atomic_new(path, bytes)? {
        return Ok(());
    }
    // Retrying a partial save must not overwrite a previous/backup asset.
    if read_thumbnail(path).is_some_and(|(existing, _)| existing == bytes) {
        Ok(())
    } else {
        Err(asset_collision(path))
    }
}
