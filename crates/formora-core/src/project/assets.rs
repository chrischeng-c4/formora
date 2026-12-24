//! Large data beside the document. A file has the name of its content and never changes.
use super::disk::{self, Failure};
use super::{AssetId, MAX_ASSET_BYTES};
use crate::error::{Code, Error};
use crate::operation::Result;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Arc;

/// Assets that a call made and that are not saved yet.
pub type NewAssets = BTreeMap<AssetId, Arc<[u8]>>;

const FOLDER: &str = "assets";

/// The path of an error about one asset. It is the same in every call.
pub(crate) fn place(id: &AssetId) -> String {
    format!("/{FOLDER}/{id}")
}

/// Whether the error is about the file of an asset and not about an input.
pub(crate) fn is_about_asset(error: &Error) -> bool {
    let name = error.path.strip_prefix('/');
    let name = name.and_then(|path| path.strip_prefix(FOLDER)?.strip_prefix('/'));
    name.is_some_and(|name| name.parse::<AssetId>().is_ok())
}

/// The content of an asset of the project at `folder`, if it fits the name.
pub(crate) fn read(folder: &Path, id: &AssetId) -> Result<Vec<u8>> {
    let damaged = |message: &str| {
        Error::new(Code::ProjectCorrupt, place(id), message)
            .hint("restore the file, or set the mesh again")
    };
    match disk::read(&folder.join(FOLDER).join(id.to_string()), MAX_ASSET_BYTES) {
        Ok(bytes) if AssetId::of(&bytes) == *id => Ok(bytes),
        Ok(_) => Err(damaged("the content of the asset does not fit its name")),
        Err(Failure::TooLarge) => Err(too_large(place(id))),
        Err(Failure::NotAFile) => Err(damaged("the asset is not a regular file")),
        Err(Failure::Io(error)) if disk::is_absent(&error) => {
            Err(damaged("the file of the asset is absent"))
        }
        Err(Failure::Io(error)) => {
            let message = format!("cannot read the asset: {error}");
            Err(Error::new(Code::ProjectIo, place(id), message))
        }
    }
}

fn too_large(path: String) -> Error {
    let message = format!("an asset has at most {MAX_ASSET_BYTES} bytes");
    Error::new(Code::LimitExceeded, path, message)
}

/// Accepts data for a new asset.
pub(crate) fn check_size(bytes: &[u8]) -> Result<()> {
    if bytes.len() as u64 > MAX_ASSET_BYTES {
        return Err(too_large(String::new()));
    }
    Ok(())
}

/// Writes the assets that the project does not have, or has with a damaged content.
pub(super) fn write(project: &Path, assets: &NewAssets) -> io::Result<()> {
    if assets.is_empty() {
        return Ok(());
    }
    let folder = disk::subfolder(project, FOLDER)?;
    for (id, bytes) in assets {
        let path = folder.join(id.to_string());
        let found = disk::read(&path, bytes.len() as u64);
        if !found.is_ok_and(|found| found[..] == bytes[..]) {
            disk::replace(&path, bytes)?;
        }
    }
    // Also for a file that was there: the process that wrote it can have stopped before this.
    disk::sync_folder(&folder)
}

/// Removes what a crash left.
pub(super) fn clean(project: &Path) {
    disk::clean(&project.join(FOLDER), |name| {
        let name = name.strip_suffix(disk::UNFINISHED);
        name.is_some_and(|name| name.parse::<AssetId>().is_ok())
    });
}

/// The number of assets, and their bytes together.
pub(super) fn measure(project: &Path) -> io::Result<(u64, u64)> {
    disk::measure(&project.join(FOLDER), |name| {
        name.parse::<AssetId>().is_ok()
    })
}
