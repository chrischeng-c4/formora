//! A mesh that is cheap to copy and that can still be in a file of its project.
use super::{MeshAsset, from_bytes, to_bytes};
use crate::error::{Code, Error};
use crate::operation;
use crate::project::{AssetId, assets};
use crate::scene;
use serde::{Deserialize, Deserializer, Serialize, Serializer, ser};
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// A shared mesh of a scene. Copies share the mesh and everything that is known about it, so
/// a mesh that nobody changes is read, validated and hashed once.
#[derive(Debug, Clone)]
pub struct MeshHandle(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    /// Empty as long as nobody has read the file in `folder`.
    mesh: OnceLock<operation::Result<MeshAsset>>,
    /// Known from the start for a mesh of a project.
    id: OnceLock<AssetId>,
    valid: OnceLock<scene::Result<()>>,
    /// The project whose assets contain the mesh.
    folder: Option<Arc<Path>>,
}

impl From<MeshAsset> for MeshHandle {
    fn from(mesh: MeshAsset) -> Self {
        Self(Arc::new(Shared {
            mesh: OnceLock::from(Ok(mesh)),
            id: OnceLock::new(),
            valid: OnceLock::new(),
            folder: None,
        }))
    }
}

impl MeshHandle {
    /// The mesh with this name in the project at `folder`. Nothing is read yet.
    pub(crate) fn stored(folder: Arc<Path>, id: AssetId) -> Self {
        Self(Arc::new(Shared {
            mesh: OnceLock::new(),
            id: OnceLock::from(id),
            valid: OnceLock::new(),
            folder: Some(folder),
        }))
    }

    /// Reads the file if nobody did that before. The mesh can break a rule until
    /// [`scene::Scene::validate`] or [`scene::Scene::mesh`] has checked it.
    pub fn get(&self) -> operation::Result<&MeshAsset> {
        let mesh = self.0.mesh.get_or_init(|| {
            let folder = self.0.folder.as_deref();
            let folder = folder.expect("only a mesh of a project starts without content");
            let id = self.id();
            from_bytes(&assets::read(folder, &id)?).map_err(|error| {
                let message = format!("the asset is not a mesh: {error}");
                Error::new(Code::ProjectCorrupt, assets::place(&id), message)
            })
        });
        mesh.as_ref().map_err(Clone::clone)
    }

    /// The mesh, if it is in memory.
    pub(crate) fn loaded(&self) -> Option<&MeshAsset> {
        self.0.mesh.get()?.as_ref().ok()
    }

    /// The mesh for a change. It is copied first if another handle shares it.
    pub fn make_mut(&mut self) -> operation::Result<&mut MeshAsset> {
        // A handle without a project knows nothing yet about the content that it gets.
        if self.0.folder.is_some() || Arc::get_mut(&mut self.0).is_none() {
            *self = self.get()?.clone().into();
        }
        let shared = Arc::get_mut(&mut self.0).expect("nobody else has the new handle");
        shared.id = OnceLock::new();
        shared.valid = OnceLock::new();
        let mesh = shared.mesh.get_mut();
        Ok(mesh
            .and_then(|mesh| mesh.as_mut().ok())
            .expect("a handle without a project has its mesh"))
    }

    /// The rules inside a mesh that is in memory.
    pub(crate) fn validate(&self) -> scene::Result<()> {
        let Some(mesh) = self.loaded() else {
            return Ok(());
        };
        self.0.valid.get_or_init(|| mesh.validate()).clone()
    }

    /// The name that the mesh has as an asset.
    pub(crate) fn id(&self) -> AssetId {
        *self.0.id.get_or_init(|| {
            let mesh = self.loaded().expect("a mesh without a name is in memory");
            AssetId::of(&to_bytes(mesh))
        })
    }

    pub(crate) fn is_stored_in(&self, folder: &Path) -> bool {
        self.0.folder.as_deref() == Some(folder)
    }

    /// Whether both share one mesh. Then nothing about it can differ.
    pub fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Never reads a file: the name of an asset tells its content.
impl PartialEq for MeshHandle {
    fn eq(&self, other: &Self) -> bool {
        if self.is_same(other) {
            return true;
        }
        match (self.loaded(), other.loaded()) {
            (Some(a), Some(b)) if self.0.id.get().is_none() && other.0.id.get().is_none() => a == b,
            _ => self.id() == other.id(),
        }
    }
}

/// The mesh itself, as in a scene file. A program that can have unread meshes calls
/// [`scene::Scene::read_meshes`] first, because this error has no code.
impl Serialize for MeshHandle {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.get()
            .map_err(ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for MeshHandle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        MeshAsset::deserialize(deserializer).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mesh(x: f64) -> MeshHandle {
        let mut mesh = MeshAsset::default();
        mesh.vertices.insert("a".into(), [x, 0.0, 0.0]);
        mesh.into()
    }

    #[test]
    fn a_change_leaves_the_other_copies_and_forgets_what_was_known() {
        let first = mesh(1.0);
        let id = first.id();
        first.validate().unwrap();
        let mut second = first.clone();
        assert!(second.is_same(&first));
        second
            .make_mut()
            .unwrap()
            .vertices
            .insert("a".into(), [f64::NAN, 0.0, 0.0]);
        assert!(second.validate().is_err());
        assert!(second.id() != id && second != first);
        assert_eq!(first.get().unwrap().vertices["a"][0], 1.0);
        // Nobody shares it now, so it changes in place.
        let place: *const MeshAsset = second.get().unwrap();
        let mesh = second.make_mut().unwrap();
        mesh.vertices.insert("a".into(), [1.0, 0.0, 0.0]);
        assert!(std::ptr::eq(place, mesh));
        assert!(second == first && second.id() == id);
        second.validate().unwrap();
    }

    #[test]
    fn a_comparison_reads_no_file() {
        let first = mesh(1.0);
        let folder: Arc<Path> = Path::new("absent").into();
        let stored = MeshHandle::stored(folder, first.id());
        assert!(stored == first && stored != mesh(2.0));
        assert!(stored.loaded().is_none());
        stored.validate().unwrap();
        let error = stored.clone().make_mut().unwrap_err();
        assert_eq!(error.code, Code::ProjectCorrupt);
        assert_eq!(error.path, assets::place(&first.id()));
    }
}
