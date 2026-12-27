//! A mesh that is cheap to copy and that can still be in a file of its project.
use super::topology::{AssetRest, Mesh};
use super::{
    FORASST_MAGIC, FORMESH_MAGIC, MeshAsset, encode_topology, from_bytes, to_bytes,
    topology_from_bytes,
};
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

type TopologyData = (Mesh, Option<AssetRest>);

#[derive(Debug)]
struct Shared {
    /// Empty as long as nobody has read the file or converted from `topology`.
    mesh: OnceLock<operation::Result<MeshAsset>>,
    /// Empty as long as nobody has read the file or converted from `mesh`.
    topology: OnceLock<operation::Result<TopologyData>>,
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
            topology: OnceLock::new(),
            id: OnceLock::new(),
            valid: OnceLock::new(),
            folder: None,
        }))
    }
}

fn mesh_to_asset(mesh: &Mesh, rest: Option<&AssetRest>) -> operation::Result<MeshAsset> {
    let default_rest = AssetRest::default();
    let rest = rest.unwrap_or(&default_rest);
    mesh.to_asset(rest)
        .map_err(|error| Error::new(error.code.as_code(), "", error.message))
}

impl MeshHandle {
    /// Creates a handle backed directly by a topology [`Mesh`] and optional legacy metadata.
    pub fn from_topology(mesh: Mesh, rest: Option<AssetRest>) -> Self {
        let rest = rest.filter(|rest| *rest != AssetRest::default());
        Self(Arc::new(Shared {
            mesh: OnceLock::new(),
            topology: OnceLock::from(Ok((mesh, rest))),
            id: OnceLock::new(),
            valid: OnceLock::from(Ok(())),
            folder: None,
        }))
    }

    /// The mesh with this name in the project at `folder`. Nothing is read yet.
    pub(crate) fn stored(folder: Arc<Path>, id: AssetId) -> Self {
        Self(Arc::new(Shared {
            mesh: OnceLock::new(),
            topology: OnceLock::new(),
            id: OnceLock::from(id),
            valid: OnceLock::new(),
            folder: Some(folder),
        }))
    }

    /// Reads the file if nobody did that before. The mesh can break a rule until
    /// [`scene::Scene::validate`] or [`scene::Scene::mesh`] has checked it.
    pub fn get(&self) -> operation::Result<&MeshAsset> {
        let mesh = self.0.mesh.get_or_init(|| {
            if let Some(topology) = self.0.topology.get() {
                let (mesh, rest) = topology.as_ref().map_err(Clone::clone)?;
                return mesh_to_asset(mesh, rest.as_ref());
            }
            let folder = self.0.folder.as_deref();
            let folder = folder.expect("only a mesh of a project starts without content");
            let id = self.id();
            let bytes = assets::read(folder, &id)?;
            if bytes.starts_with(FORMESH_MAGIC) || bytes.starts_with(FORASST_MAGIC) {
                let (mesh, rest) = topology_from_bytes(&bytes).map_err(|error| {
                    let message = format!("the asset is not a mesh: {error}");
                    Error::new(Code::ProjectCorrupt, assets::place(&id), message)
                })?;
                let asset = mesh_to_asset(&mesh, rest.as_ref())?;
                let _ = self.0.topology.set(Ok((mesh, rest)));
                return Ok(asset);
            }
            from_bytes(&bytes).map_err(|error| {
                let message = format!("the asset is not a mesh: {error}");
                Error::new(Code::ProjectCorrupt, assets::place(&id), message)
            })
        });
        mesh.as_ref().map_err(Clone::clone)
    }

    /// The topology representation of this mesh, reading or converting lazily.
    pub fn topology(&self) -> operation::Result<&TopologyData> {
        let data = self.0.topology.get_or_init(|| {
            if let Some(mesh) = self.0.mesh.get() {
                let asset = mesh.as_ref().map_err(Clone::clone)?;
                let result = if matches!(self.0.valid.get(), Some(Ok(()))) {
                    Mesh::from_validated_asset(asset)
                } else {
                    Mesh::from_asset(asset)
                };
                let (topo, rest) =
                    result.map_err(|error| Error::new(error.code.as_code(), "", error.message))?;
                let rest = (rest != AssetRest::default()).then_some(rest);
                return Ok((topo, rest));
            }
            let folder = self.0.folder.as_deref();
            let folder = folder.expect("only a mesh of a project starts without content");
            let id = self.id();
            let bytes = assets::read(folder, &id)?;
            topology_from_bytes(&bytes).map_err(|error| {
                let message = format!("the asset is not a mesh: {error}");
                Error::new(Code::ProjectCorrupt, assets::place(&id), message)
            })
        });
        data.as_ref().map_err(Clone::clone)
    }

    /// Encodes the mesh into its canonical project asset bytes.
    pub(crate) fn to_bytes(&self) -> operation::Result<Vec<u8>> {
        if let Some(Ok((mesh, rest))) = self.0.topology.get() {
            return Ok(encode_topology(mesh, rest.as_ref()));
        }
        if matches!(self.0.valid.get(), Some(Ok(()))) {
            if let Ok((mesh, rest)) = self.topology() {
                return Ok(encode_topology(mesh, rest.as_ref()));
            }
        }
        Ok(to_bytes(self.get()?))
    }

    /// The mesh, if it is in memory.
    pub(crate) fn loaded(&self) -> Option<&MeshAsset> {
        self.0.mesh.get()?.as_ref().ok()
    }

    /// The mesh for a change. It is copied first if another handle shares it.
    pub fn make_mut(&mut self) -> operation::Result<&mut MeshAsset> {
        // A handle without a project knows nothing yet about the content that it gets.
        if self.0.folder.is_some()
            || self.0.mesh.get().is_none()
            || Arc::get_mut(&mut self.0).is_none()
        {
            *self = self.get()?.clone().into();
        }
        let shared = Arc::get_mut(&mut self.0).expect("nobody else has the new handle");
        shared.topology = OnceLock::new();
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
    pub fn id(&self) -> AssetId {
        *self.0.id.get_or_init(|| {
            if let Some(Ok((mesh, rest))) = self.0.topology.get() {
                return AssetId::of(&encode_topology(mesh, rest.as_ref()));
            }
            if matches!(self.0.valid.get(), Some(Ok(()))) {
                if let Ok((mesh, rest)) = self.topology() {
                    return AssetId::of(&encode_topology(mesh, rest.as_ref()));
                }
            }
            let mesh = self.loaded().expect("a mesh without a name is in memory");
            AssetId::of(&to_bytes(mesh))
        })
    }

    pub(crate) fn is_stored_in(&self, folder: &Path) -> bool {
        self.0.folder.as_deref() == Some(folder)
    }

    pub(crate) fn stored_folder(&self) -> Option<Arc<Path>> {
        self.0.folder.clone()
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

    #[test]
    fn id_and_to_bytes_reuse_validated_topology_and_preserve_invalid_fallback() {
        let valid = mesh(1.0);
        valid.validate().unwrap();
        let expected_id = AssetId::of(&to_bytes(valid.get().unwrap()));
        assert_eq!(valid.id(), expected_id);
        assert!(valid.0.topology.get().is_some());
        assert_eq!(valid.to_bytes().unwrap(), to_bytes(valid.get().unwrap()));

        // `to_bytes` on a fresh validated handle also populates topology cache.
        let valid2 = mesh(2.0);
        valid2.validate().unwrap();
        let bytes2 = valid2.to_bytes().unwrap();
        assert!(valid2.0.topology.get().is_some());
        assert_eq!(bytes2, to_bytes(valid2.get().unwrap()));

        // An invalid mesh falls back cleanly without panicking.
        let mut invalid = mesh(1.0);
        invalid
            .make_mut()
            .unwrap()
            .vertices
            .insert("a".into(), [f64::NAN, 0.0, 0.0]);
        assert!(invalid.validate().is_err());
        assert_ne!(invalid.id(), expected_id);
        assert!(invalid.0.topology.get().is_none());
    }

    #[test]
    fn to_bytes_falls_back_when_cached_topology_is_limit_exceeded() {
        use super::super::{Triangle, UvLayout};
        use std::collections::BTreeMap;

        let mut asset = MeshAsset::default();
        asset.vertices.insert("a".into(), [0.0, 0.0, 0.0]);
        asset.vertices.insert("b".into(), [1.0, 0.0, 0.0]);
        asset.vertices.insert("c".into(), [0.0, 1.0, 0.0]);
        let mut uv_layers = BTreeMap::new();
        let mut layout_layers = Vec::new();
        for i in 0..65 {
            let name = format!("uv{i}");
            uv_layers.insert(name.clone(), [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
            layout_layers.push(name);
        }
        asset.triangles.insert(
            "t".into(),
            Triangle {
                vertices: ["a".into(), "b".into(), "c".into()],
                uv_layers,
                corner_normals: None,
                corner_colors: None,
                material_slot: None,
            },
        );
        asset.uv_layout = Some(UvLayout {
            layers: layout_layers,
            active: None,
        });

        let handle = MeshHandle::from(asset);
        handle.validate().unwrap();
        let id = handle.id();
        assert!(matches!(handle.0.topology.get(), Some(Err(_))));
        let bytes = handle.to_bytes().unwrap();
        assert_eq!(AssetId::of(&bytes), id);
    }
}
