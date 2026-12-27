//! The error of every operation, and the list of its codes.
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};
use std::fmt;

// One line for each code gives the variant, its name and its meaning. The three would
// otherwise stand in three places, and the reference lists all of them.
macro_rules! codes {
    ($($variant:ident $name:literal $meaning:literal,)*) => {
        /// A stable name of the form `area.reason`. The message can change, the code cannot.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Code {
            $(#[doc = $meaning] $variant,)*
        }

        impl Code {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }

            /// One sentence for the reference.
            pub const fn meaning(self) -> &'static str {
                match self {
                    $(Self::$variant => $meaning,)*
                }
            }
        }
    };
}

codes! {
    AiTreeTooDeep "ai.tree_too_deep" "A behavior tree exceeds the maximum depth of 32.",
    AiUnknownNode "ai.unknown_node" "A behavior tree contains an unknown node type.",
    AlembicIgnored "alembic.ignored" "An unsupported Alembic schema or node was skipped.",
    AlembicParseError "alembic.parse_error" "The Alembic file is truncated, corrupt, cyclic or invalid.",
    AlembicUnsupportedFormat "alembic.unsupported_format" "The Alembic file uses an unsupported container format such as HDF5.",
    AnimActionExists "anim.action_exists" "An animation action already has this ID.",
    AnimActionNotFound "anim.action_not_found" "No animation action has this ID.",
    AnimBlendSpaceDegenerate "anim.blend_space_degenerate" "Blend space samples overlap or 2D samples are all collinear.",
    AnimDriverCycle "anim.driver_cycle" "Drivers form a circular dependency.",
    AnimExpressionInvalid "anim.expression_invalid" "A driver expression is not valid.",
    AnimGaitInvalid "anim.gait_invalid" "A gait generation parameter is invalid or out of range.",
    AnimIkUnreachable "anim.ik_unreachable" "An IK target lies beyond the chain reach; the chain straightened toward it.",
    AnimLimitExceeded "anim.limit_exceeded" "An animation channel exceeded the keyframe limit.",
    AnimParameterUnknown "anim.parameter_unknown" "An animation graph or simulation references an unknown parameter.",
    AnimRootMissing "anim.root_missing" "The rig does not have a root bone for root motion extraction or removal.",
    AnimRotationModeConflict "anim.rotation_mode_conflict" "An action mixes quaternion and Euler rotation channels on the same entity.",
    AnimTargetNotFound "anim.target_not_found" "The target property pointer is invalid or missing.",
    AnimValueNotFinite "anim.value_not_finite" "Animation evaluation produced division by zero or a non-finite value.",
    AssetCycle "asset.cycle" "Asset library or linked asset references form a circular dependency.",
    AssetInvalidPattern "asset.invalid_pattern" "A naming regex pattern is malformed or exceeds the complexity bound.",
    AssetLibraryExists "asset.library_exists" "An asset library with this name is already registered.",
    AssetLibraryNotFound "asset.library_not_found" "The asset library is not registered or its project folder does not exist.",
    AssetNotFound "asset.not_found" "No asset with this ID exists in the library or project.",
    AssetOverrideUnsupported "asset.override_unsupported" "Only transform, material and visible can be overridden on a linked asset.",
    AssetSourceChanged "asset.source_changed" "A linked asset changed in its source library since it was linked.",
    BakeInvalidValue "bake.invalid_value" "A baking parameter is invalid or out of range.",
    BakeMissedTexels "bake.missed_texels" "One or more bake rays missed the source geometry.",
    BakeMissingUv "bake.missing_uv" "The target mesh is missing the required UV layer for baking.",
    BakeOverlappingUv "bake.overlapping_uv" "The target UV layer contains overlapping triangles.",
    BakeTargetNotFound "bake.target_not_found" "The target or source bake entity or mesh asset does not exist.",
    BenchHardwareMismatch "bench.hardware_mismatch" "Benchmark reports were collected on different hardware and cannot be compared.",
    BenchUnknownSuite "bench.unknown_suite" "No benchmark suite has this name.",
    BudgetExceeded "budget.exceeded" "One or more scene cost or timing budgets were exceeded.",
    BudgetNotFound "budget.not_found" "No budget with this name exists in the project.",
    AudioBusCycle "audio.bus_cycle" "Audio bus parent relationships form a cycle or reparent master.",
    AudioClipped "audio.clipped" "Audio samples exceeded 0 dBFS and were clamped when written as pcm16.",
    AudioTooLarge "audio.too_large" "The audio file exceeds the 256 MiB limit.",
    AudioTruncated "audio.truncated" "The WAV file or chunk is truncated or incomplete.",
    AudioUnknownSound "audio.unknown_sound" "No audio sound asset has this ID.",
    AudioUnsupportedFormat "audio.unsupported_format" "The WAV format, bit depth, channel count, or sample rate is not supported.",
    BuildingInvalidFootprint "building.invalid_footprint" "A building footprint polygon is degenerate, self-intersecting, or has fewer than 3 vertices.",
    BuildingInvalidParameter "building.invalid_parameter" "A building parameter or ID is invalid or out of range.",
    AnnotationTooLong "annotation.too_long" "The annotation text exceeds 2,000 characters.",
    CameraNotFound "camera.not_found" "No camera entity has this ID.",
    CameraTargetNotFound "camera.target_not_found" "The camera target entity does not exist.",
    CharacterInvalidCapsule "character.invalid_capsule" "The character capsule dimensions or movement parameters are invalid.",
    CharacterInvalidInput "character.invalid_input" "Character simulation inputs are invalid or not strictly increasing by frame.",
    CharacterStartBlocked "character.start_blocked" "The character starts overlapping a solid obstacle.",
    CliUsage "cli.usage" "The command line is wrong.",
    ClothGroupNotFound "cloth.group_not_found" "The named pin vertex group does not exist on the cloth mesh.",
    ClothInvalidValue "cloth.invalid_value" "A cloth parameter or entity configuration is invalid or out of range.",
    ClothLimitExceeded "cloth.limit_exceeded" "The cloth mesh exceeds the 100,000 vertex limit.",
    ClothNotFound "cloth.not_found" "No cloth component exists on this entity.",
    CollectionExists "collection.exists" "A collection already has this ID.",
    CollectionNotFound "collection.not_found" "No collection has this ID.",
    CompositeCycle "composite.cycle" "A composite node graph contains a cycle.",
    CompositeInvalidParameter "composite.invalid_parameter" "A composite node parameter is invalid or out of range.",
    CompositeMissingInput "composite.missing_input" "A composite node or output is missing a required input or references an unknown node.",
    CompositeNotFound "composite.not_found" "No composite node graph has this ID.",
    CompositeSizeMismatch "composite.size_mismatch" "Connected composite images have different dimensions without a transform resize node.",
    CompositeTypeMismatch "composite.type_mismatch" "A composite node connection connects incompatible socket types.",
    CompositeUnknownNode "composite.unknown_node" "A composite node specifies an unknown node type.",
    ConstraintChainInvalid "constraint.chain_invalid" "The IK chain length is out of range or exceeds available ancestors.",
    ConstraintCycle "constraint.cycle" "Constraints form a circular dependency.",
    ConstraintExists "constraint.exists" "A constraint already has this ID.",
    ConstraintInvalidValue "constraint.invalid_value" "A constraint parameter or influence value is invalid.",
    ConstraintNotFound "constraint.not_found" "No constraint has this ID.",
    ConstraintTargetNotFound "constraint.target_not_found" "A constraint target or pole reference does not exist.",
    CookMissingAsset "cook.missing_asset" "A referenced asset blob is missing or corrupted.",
    CookOutputNotEmpty "cook.output_not_empty" "The output folder is non-empty or is not a cooked/package folder.",
    CookUnsupportedTarget "cook.unsupported_target" "The target platform triple is not supported.",
    CurveExists "curve.exists" "A curve already has this ID.",
    CurveInvalid "curve.invalid" "A curve definition or parameter is invalid or out of range.",
    CurveNotFound "curve.not_found" "No curve has this ID.",
    DoorExists "door.exists" "A door already has this ID.",
    DoorNotFound "door.not_found" "No door has this ID.",
    EditClipNotFound "edit.clip_not_found" "No clip with this ID exists in the edit timeline.",
    EditExists "edit.exists" "An edit timeline already has this ID.",
    EditInvalidParameter "edit.invalid_parameter" "An edit timeline, clip, track, or transition parameter is invalid or out of range.",
    EditNotFound "edit.not_found" "No edit timeline has this ID.",
    EditOverlap "edit.overlap" "Two clips overlap on the same track without a transition.",
    EditSourceOutOfRange "edit.source_out_of_range" "The clip source range exceeds the length of its media or audio asset.",
    DrawingAlreadyExists "drawing.already_exists" "A drawing already has this ID.",
    DrawingInvalidPoint "drawing.invalid_point" "A stroke point, pressure, width, color, or offset is non-finite, empty, or out of range.",
    DrawingLayerNotFound "drawing.layer_not_found" "No layer with this name exists in the drawing.",
    DrawingLimitExceeded "drawing.limit_exceeded" "A drawing exceeded its point count limit.",
    DrawingNotFound "drawing.not_found" "No drawing has this ID.",
    DrawingStrokeMismatch "drawing.stroke_mismatch" "Keyframes being interpolated have different stroke counts.",
    DrawingStrokeNotFound "drawing.stroke_not_found" "No stroke with this ID exists in the drawing.",
    EntityExists "entity.exists" "An entity already has this ID.",
    EntityNotFound "entity.not_found" "No entity has this ID.",
    EventCascadeLimit "event.cascade_limit" "Event processing exceeded the per-tick cascade limit of 64.",
    FluidDomainTooLarge "fluid.domain_too_large" "A fluid domain exceeds the axis or total cell limit.",
    FluidInvalidBounds "fluid.invalid_bounds" "A fluid domain has invalid bounds where min >= max or coordinates are not finite.",
    FluidUnstable "fluid.unstable" "The fluid solver diverged or produced non-finite values.",
    FractureNonManifold "fracture.non_manifold" "The mesh to fracture is not closed or has non-manifold topology.",
    FractureNotFound "fracture.not_found" "No fracture setup exists on this entity.",
    FractureTooManyPieces "fracture.too_many_pieces" "The requested piece count exceeds the limit of 5000.",
    FbxIgnored "fbx.ignored" "An unsupported FBX node or feature was skipped.",
    FbxParseError "fbx.parse_error" "The FBX file is truncated, corrupt or violates binary FBX rules.",
    FbxUnsupportedFormat "fbx.unsupported_format" "The FBX file uses an unsupported format such as ASCII or 6.x.",
    GameComponentUnknown "game.component_unknown" "No game component or rule has this name.",
    GameTemplateUnknown "game.template_unknown" "No game template has this name.",
    GpuUnavailable "gpu.unavailable" "No GPU compute adapter is available, or this build was compiled without GPU support.",
    GuideNotFound "guide.not_found" "No guide topic has this name.",
    HistoryEmpty "history.empty" "There are not that many steps to undo or redo.",
    HistoryUnavailable "history.unavailable" "The requested revision is not in the project history.",
    ImageInvalid "image.invalid" "The image file cannot be read or is not a valid PNG.",
    ImageSizeMismatch "image.size_mismatch" "The two images have different dimensions.",
    InputBadReference "input.bad_reference" "A $ref in a batch leads to no earlier result.",
    InputInvalid "input.invalid" "The input is not JSON, or a value has the wrong type or range.",
    InputUnknownAction "input.unknown_action" "The input log uses an action or axis that is not in the input map.",
    InputUnknownField "input.unknown_field" "The input has a field that the operation does not know.",
    InputUnsupported "input.unsupported" "The operation cannot be used in this way.",
    InputValueOutOfRange "input.value_out_of_range" "An input action or axis value is outside -1.0 to 1.0.",
    IoBaked "io.baked" "Non-glTF drivers, constraints, or state machines were baked to keyframes on export.",
    IoInvalidFile "io.invalid_file" "The file is absent, truncated, malformed or breaks format rules.",
    IoLimitExceeded "io.limit_exceeded" "The file exceeds the import size limit.",
    IoOutputExists "io.output_exists" "The output file already exists and overwrite was not set.",
    IoPathEscape "io.path_escape" "An external URI or companion file path leaves the source folder.",
    IoUnsupportedFeature "io.unsupported_feature" "The file requires an extension or feature that is not supported.",
    LightInvalidValue "light.invalid_value" "A light or environment parameter is invalid or out of range.",
    LightLimitExceeded "light.limit_exceeded" "The scene exceeded the light limit (256 lights or 16 shadow-casting lights).",
    LightNotFound "light.not_found" "No light has this ID.",
    LimitExceeded "limit.exceeded" "The input is larger than a stated limit.",
    LodClusterLimit "lod.cluster_limit" "More than 1,000,000 clusters are visible at once.",
    LodNotFound "lod.not_found" "No cluster LOD asset exists for this mesh.",
    LodStale "lod.stale" "The mesh asset changed after its cluster LOD was built.",
    LodTriangleLimit "lod.triangle_limit" "The mesh exceeds the cluster LOD limit of 20,000,000 triangles.",
    LodUnsupportedMesh "lod.unsupported_mesh" "The mesh is empty, degenerate, or non-manifold and cannot build a cluster LOD.",
    MaskInvalidParameter "mask.invalid_parameter" "A spline mask parameter, vertex, feather radius, or frame range is invalid.",
    MaskNotFound "mask.not_found" "No spline mask has this ID.",
    MaterialClosureMismatch "material.closure_mismatch" "The material project does not name exactly the files that it uses.",
    MaterialExists "material.exists" "A material already has this ID.",
    MaterialGraphCycle "material.graph_cycle" "A material node graph, function call graph, or instance chain contains a cycle.",
    MaterialHashMismatch "material.hash_mismatch" "A file of the material project has another SHA-256.",
    MaterialImageMissing "material.image_missing" "An image of the material project cannot be read.",
    MaterialInvalidBinding "material.invalid_binding" "A binding of the material project is not valid.",
    MaterialInvalidImage "material.invalid_image" "An image of the material project is damaged.",
    MaterialInvalidPath "material.invalid_path" "A path in the material project is not portable or leaves its folder.",
    MaterialInvalidProject "material.invalid_project" "The material project file is not valid.",
    MaterialInvalidRequest "material.invalid_request" "The request is not valid.",
    MaterialInvalidRoots "material.invalid_roots" "The roots do not match the scene of the material project.",
    MaterialInvalidSample "material.invalid_sample" "A sample point does not exist or is out of range.",
    MaterialInvalidScene "material.invalid_scene" "The scene of the material project is not valid.",
    MaterialIoError "material.io_error" "The file system refused a read or a write.",
    MaterialLimitExceeded "material.limit_exceeded" "A material node graph exceeded the node count or function call depth limit.",
    MaterialMissingInput "material.missing_input" "A material node or output is missing a required input or names a nonexistent node.",
    MaterialMissingUv "material.missing_uv" "A textured face has no UV layer of the bound name.",
    MaterialNotFound "material.not_found" "No material has this ID.",
    MaterialOutputExists "material.output_exists" "The output folder already exists.",
    MaterialProjectMissing "material.project_missing" "The material project file cannot be read.",
    MaterialSceneMissing "material.scene_missing" "The scene of the material project cannot be read.",
    MaterialTypeMismatch "material.type_mismatch" "A material node input, output, or parameter override has an incompatible type.",
    MaterialUnknownNode "material.unknown_node" "A material node specifies an unknown node type.",
    MaterialUnknownParameter "material.unknown_parameter" "A material instance overrides a parameter that is not declared by its parent.",
    MaterialUnsupportedImage "material.unsupported_image" "The image format is not supported.",
    MaterialUnsupportedProducer "material.unsupported_producer" "The producer of the material project is not supported.",
    MaterialUnsupportedProfile "material.unsupported_profile" "The profile of the material project is not supported.",
    MaterialUnsupportedSceneState "material.unsupported_scene_state" "The scene has content that the profile excludes.",
    MergeConflictNotFound "merge.conflict_not_found" "No unresolved merge conflict has this path.",
    MergeUnresolved "merge.unresolved" "The project has unresolved merge conflicts.",
    MediaExists "media.exists" "A media clip already has this ID.",
    MediaNotFound "media.not_found" "No media clip has this ID.",
    MediaUnsupportedFormat "media.unsupported_format" "The imported media format is not supported (use an AVI file or a PNG/EXR frame directory).",
    MeshAlreadyExists "mesh.already_exists" "A mesh asset already has this ID.",
    MeshAttributeExists "mesh.attribute_exists" "A layer already has this name.",
    MeshAttributeMismatch "mesh.attribute_mismatch" "The value or element does not match the domain or type of the layer.",
    MeshAttributeNotFound "mesh.attribute_not_found" "No layer has this name.",
    MeshBevelOverlap "mesh.bevel_overlap" "Bevel width causes adjacent bevels or faces to overlap or self-intersect.",
    MeshBooleanEmpty "mesh.boolean_empty" "The boolean operation produced an empty mesh with zero faces.",
    MeshBooleanNotClosed "mesh.boolean_not_closed" "A boolean input mesh is not closed or consistently orientable.",
    MeshCollapsedPolygonCorners "mesh.collapsed_polygon_corners" "Some corners of a polygon are in no triangle.",
    MeshDegeneratePolygon "mesh.degenerate_polygon" "A polygon has no area.",
    MeshDissolveInvalid "mesh.dissolve_invalid" "Dissolving these elements would create an invalid face or a face with a hole.",
    MeshElementInUse "mesh.element_in_use" "An edge or face still uses the element.",
    MeshExists "mesh.exists" "A mesh asset already has this ID.",
    MeshInvalidAsset "mesh.invalid_asset" "The older mesh asset breaks its own rules.",
    MeshInvalidEdit "mesh.invalid_edit" "The elements do not fit the edit.",
    MeshInvalidEncoding "mesh.invalid_encoding" "The bytes are not a mesh in the form that encode writes.",
    MeshInvalidFace "mesh.invalid_face" "A face has fewer than 3 corners or repeats a vertex in a row.",
    MeshInvalidParameter "mesh.invalid_parameter" "A primitive parameter is not finite or out of range.",
    MeshInvalidReference "mesh.invalid_reference" "An ID, index or removed handle names no element.",
    MeshInvalidSelector "mesh.invalid_selector" "The selection condition is unknown, malformed, too deep or does not apply to this domain.",
    MeshInvalidValue "mesh.invalid_value" "A number is not finite or out of range, or a name or text has a wrong length.",
    MeshLimitExceeded "mesh.limit_exceeded" "A limit of a mesh was exceeded.",
    MeshLoopMismatch "mesh.loop_mismatch" "The two edge loops have different edge counts or cannot be bridged.",
    MeshNonManifold "mesh.non_manifold" "Unsupported non-manifold topology, inconsistent winding, or non-manifold contact.",
    MeshNotALoop "mesh.not_a_loop" "The selected edges do not form a closed simple boundary loop.",
    MeshNotClosed "mesh.not_closed" "The mesh is not closed, so its volume is not defined.",
    MeshNotFound "mesh.not_found" "No mesh asset has this ID.",
    MeshNotOrientable "mesh.not_orientable" "The surface is not orientable, so face normals cannot be made consistent.",
    MeshNotRepresentable "mesh.not_representable" "The older mesh asset format cannot hold the mesh.",
    MeshSelectionEmpty "mesh.selection_empty" "No elements matched the selection.",
    MeshSelectionNotFound "mesh.selection_not_found" "No saved selection on this mesh has this name.",
    MeshSelfIntersectingPolygon "mesh.self_intersecting_polygon" "A polygon crosses itself and has no triangles.",
    MeshSnapOutOfRange "mesh.snap_out_of_range" "One or more vertices exceeded max_distance and were not snapped.",
    MeshUnsupportedVersion "mesh.unsupported_version" "The encoding has a version that this program cannot read.",
    ModelClosureMismatch "model.closure_mismatch" "The model package does not name exactly the data that it uses.",
    ModelHashMismatch "model.hash_mismatch" "A file of the model package has another SHA-256.",
    ModelInvalidManifest "model.invalid_manifest" "The manifest is not valid.",
    ModelInvalidRequest "model.invalid_request" "The request is not valid.",
    ModelInvalidRoots "model.invalid_roots" "The roots do not match the scene of the package.",
    ModelInvalidScene "model.invalid_scene" "The scene of the package is not valid.",
    ModelIoError "model.io_error" "The file system refused a read or a write.",
    ModelManifestMissing "model.manifest_missing" "The manifest cannot be read.",
    ModelOutputExists "model.output_exists" "The output folder already exists.",
    ModelSceneMissing "model.scene_missing" "The scene of the package cannot be read.",
    ModelUnsupportedFeature "model.unsupported_feature" "The package has data that the profile excludes.",
    ModelUnsupportedProducer "model.unsupported_producer" "The producer of the package is not supported.",
    ModelUnsupportedProfile "model.unsupported_profile" "The profile of the package is not supported.",
    ModelUnsupportedSceneState "model.unsupported_scene_state" "The scene has content that the profile excludes.",
    ModelUnsupportedSchema "model.unsupported_schema" "The schema version is not supported.",
    ModelUnsupportedUnits "model.unsupported_units" "The units or axes are not supported.",
    ModifierCycle "modifier.cycle" "Modifiers form a circular dependency between entities.",
    ModifierExists "modifier.exists" "A modifier with this ID already exists on the entity.",
    ModifierInvalidParameter "modifier.invalid_parameter" "A modifier parameter is missing, unknown, not finite, or out of range.",
    ModifierInvalidType "modifier.invalid_type" "The entity does not hold a mesh that modifiers can evaluate.",
    ModifierLimitExceeded "modifier.limit_exceeded" "A modifier stack or its evaluated mesh exceeded a limit.",
    ModifierNotFound "modifier.not_found" "No modifier with this ID exists on the entity.",
    ModifierTargetNotFound "modifier.target_not_found" "A modifier target entity does not exist or has no mesh.",
    NavGridTooLarge "nav.grid_too_large" "The navigation heightfield grid exceeds the limit of 4,000,000 cells.",
    NavNoPath "nav.no_path" "No walkable navigation path exists between the requested points.",
    NavNotBuilt "nav.not_built" "No navigation mesh has been built for this project.",
    NavPointOffMesh "nav.point_off_mesh" "A requested start or goal point is not on the navigation mesh.",
    NavStale "nav.stale" "The scene geometry changed after the navigation mesh was built.",
    NetBindFailed "net.bind_failed" "Failed to bind the UDP socket on the requested address.",
    NetDesync "net.desync" "Final replicated state hashes disagreed between server and clients.",
    NetProjectMismatch "net.project_mismatch" "Client project content hash differs from the server's project content hash.",
    NetServerFull "net.server_full" "The server has reached its maximum client capacity.",
    NetTimeout "net.timeout" "Handshake or server communication timed out.",
    NetVersionMismatch "net.version_mismatch" "Client protocol version differs from the server's protocol version.",
    OpNotFound "op.not_found" "No operation has this name.",
    PackageCorrupt "package.corrupt" "The package manifest or a listed file is missing, resized, or has a mismatched SHA-256.",
    PackageRunnerRequired "package.runner_required" "Cross-target packaging requires an explicit --runner executable path.",
    PackageVersionMismatch "package.version_mismatch" "The package runtime version is incompatible with this Formora executable.",
    PaintImageExists "paint.image_exists" "An image with this ID already exists.",
    PaintImageNotFound "paint.image_not_found" "No image with this ID exists in the project.",
    PaintInvalidValue "paint.invalid_value" "A paint color, weight, radius, strength, dimension, or stroke value is invalid or out of range.",
    PaintLimitExceeded "paint.limit_exceeded" "An image dimension or paint limit was exceeded.",
    ParticleGpuUnsupported "particle.gpu_unsupported" "The particle system uses a module, shape, collider, or event not supported on the GPU backend.",
    ParticleGraphCycle "particle.graph_cycle" "Particle emitter event links form a cycle.",
    ParticleLimitExceeded "particle.limit_exceeded" "A particle system exceeded the 1,000,000 particle limit or emitter/module count limit.",
    ParticleNotFound "particle.not_found" "No particle system has this ID.",
    ParticleUnknownModule "particle.unknown_module" "A particle emitter references an unknown simulation module.",
    PhysicsBodyExists "physics.body_exists" "A rigid body already has this ID.",
    PhysicsBodyNotFound "physics.body_not_found" "No rigid body has this ID.",
    PhysicsDynamicTrimesh "physics.dynamic_trimesh" "A dynamic body cannot have a trimesh collider.",
    PcgCycle "pcg.cycle" "A PCG graph contains a circular dependency.",
    PcgInstanceLimit "pcg.instance_limit" "PCG generation exceeded the configured instance limit.",
    PcgInvalidParameter "pcg.invalid_parameter" "A PCG graph node parameter or operation option is invalid.",
    PcgNotFound "pcg.not_found" "No PCG graph, terrain, mesh, or exclusion shape has this ID.",
    PcgTypeMismatch "pcg.type_mismatch" "A PCG graph edge connects incompatible port types or omits a required input.",
    PcgUnknownNode "pcg.unknown_node" "A PCG graph references an unknown node type.",
    PhysicsEntityNotFound "physics.entity_not_found" "No entity has this ID for a physics operation.",
    PhysicsFieldNotFound "physics.field_not_found" "No force field has this ID.",
    PhysicsInvalidValue "physics.invalid_value" "A physics value is not finite, too large or out of range, or an ID is invalid.",
    PhysicsJointInvalid "physics.joint_invalid" "A joint names an unknown body or the same body twice, has no dynamic body, or is invalid.",
    PhysicsJointNotFound "physics.joint_not_found" "No joint has this ID.",
    PhysicsLimitExceeded "physics.limit_exceeded" "A physics count or size is over its limit.",
    PhysicsSnapshotInvalid "physics.snapshot_invalid" "A physics snapshot is damaged or too large, or the world state is damaged.",
    PhysicsSnapshotUnsupported "physics.snapshot_unsupported" "A physics snapshot has another version.",
    PhysicsWrongKind "physics.wrong_kind" "The change does not apply to a body of this kind.",
    PlayEntityLimit "play.entity_limit" "The scene has more entities than the runtime limit of 10,000.",
    PlayInputUnordered "play.input_unordered" "Input log events are not in non-decreasing tick order.",
    PlayInvalidTickRate "play.invalid_tick_rate" "The tick rate is outside 1 to 240 Hz.",
    PlayReplayMismatch "play.replay_mismatch" "A replay checkpoint hash did not match the recorded hash.",
    PlayRevisionMismatch "play.revision_mismatch" "The replay was recorded for a different project revision.",
    PlayTickLimit "play.tick_limit" "The requested tick count exceeds the runtime limit of 1,000,000.",
    ProceduralCycle "procedural.cycle" "The procedural node graph contains a dependency cycle.",
    ProceduralInvalidGraph "procedural.invalid_graph" "The procedural node graph JSON or binding is malformed or references a missing node, socket, or graph.",
    ProceduralLimitExceeded "procedural.limit_exceeded" "A procedural repeat count, face count, or instance count exceeded its limit.",
    ProceduralNotFound "procedural.not_found" "No procedural node graph has this ID.",
    ProceduralTypeMismatch "procedural.type_mismatch" "A link connects sockets with incompatible data types.",
    ProceduralUnknownNode "procedural.unknown_node" "A node references an unknown procedural node type.",
    PluginAlreadyExists "plugin.already_exists" "A plugin with this ID is already installed in the project.",
    PluginCorrupt "plugin.corrupt" "The installed plugin WASM file is missing or does not match its locked SHA-256 hash.",
    PluginForbiddenImport "plugin.forbidden_import" "The plugin WASM module imports a host function, which is forbidden by the sandbox.",
    PluginFuelExhausted "plugin.fuel_exhausted" "Plugin execution exceeded the fuel limit of 1,000,000,000.",
    PluginInvalidManifest "plugin.invalid_manifest" "The plugin manifest is malformed, has an invalid ID or ABI, or collides with a built-in domain.",
    PluginInvalidModule "plugin.invalid_module" "The plugin WASM module is malformed or missing required ABI exports.",
    PluginMemoryLimit "plugin.memory_limit" "The plugin WASM module attempted to use or grow memory beyond 256 MiB.",
    PluginNotFound "plugin.not_found" "No plugin with this ID is installed in the project.",
    PluginOutputLimit "plugin.output_limit" "The plugin output exceeded 16 MiB or emitted more than 1,000 operations.",
    PluginTooLarge "plugin.too_large" "The plugin WASM or manifest file exceeds the size limit.",
    PluginTrap "plugin.trap" "Plugin execution trapped or returned an invalid ABI response.",
    ProjectCorrupt "project.corrupt" "The project document is not a scene, or an asset is damaged.",
    ProjectExists "project.exists" "Something is already at the path of the new project.",
    ProjectIo "project.io" "The file system refused to read or save the project.",
    ProjectLocked "project.locked" "Another process is writing the project.",
    ProjectNotFound "project.not_found" "There is no project at this path.",
    ProjectRequired "project.required" "The operation needs a project and got none.",
    RagdollInvalidValue "ragdoll.invalid_value" "A ragdoll definition, bone override, mass, angle limit, or impulse value is invalid.",
    RagdollNotFound "ragdoll.not_found" "No ragdoll has this ID.",
    RagdollShortBoneMerged "ragdoll.short_bone_merged" "A bone shorter than 0.02 m was merged into its parent bone.",
    RagdollSkeletonNotFound "ragdoll.skeleton_not_found" "No rig with this ID exists for ragdoll creation.",
    RenderEmptyScene "render.empty_scene" "The scene has no visible geometry to render.",
    RenderFailed "render.failed" "The renderer could not draw or save the image.",
    RenderGpuCullingUnsupported "render.gpu_culling_unsupported" "The GPU adapter lacks compute or indirect draw support for cluster culling; fell back to CPU selection.",
    RenderInputInvalid "render.input_invalid" "The file to draw is absent, damaged or not supported.",
    RenderInvalidSetting "render.invalid_setting" "A path tracer, render, or camera lens setting is invalid or out of range.",
    RenderNoAdapter "render.no_adapter" "There is no graphics adapter.",
    RenderNonFiniteSample "render.non_finite_sample" "Path tracer discarded one or more NaN or Inf path samples.",
    RenderOutputExists "render.output_exists" "The output exists and overwrite is not true.",
    RenderPassUnsupported "render.pass_unsupported" "This version writes only one render pass per call.",
    RenderProbeLimit "render.probe_limit" "The GI probe grid exceeded the limit of 32,768 probes.",
    RenderQueueInvalidSetting "render_queue.invalid_setting" "A render queue setting is invalid or out of range.",
    RenderQueueNotFound "render_queue.not_found" "No render queue job exists at this path.",
    RenderQueueUnsupportedPassFormat "render_queue.unsupported_pass_format" "The chosen frame format does not support the requested render passes.",
    RenderSizeLimit "render.size_limit" "The image size is outside the permitted range.",
    RenderTimeLimit "render.time_limit" "The render exceeded the configured time limit and wrote no output.",
    RenderUnavailable "render.unavailable" "This build has no renderer.",
    RenderUnsupportedFormat "render.unsupported_format" "The output image format is not supported (use .exr or .png).",
    RetargetChainMissing "retarget.chain_missing" "A retarget map is missing a required chain (hips, left_leg, or right_leg).",
    RetargetMapNotFound "retarget.map_not_found" "No retarget map has this ID.",
    RetargetRestPoseInvalid "retarget.rest_pose_invalid" "A source or target rig has a degenerate or invalid rest pose for retargeting.",
    RevisionConflict "revision.conflict" "The project does not have the expected revision.",
    RigBindingStale "rig.binding_stale" "The mesh topology changed after binding to the rig.",
    RigBoneNotFound "rig.bone_not_found" "No bone with this name exists in the rig.",
    RigBoneZeroLength "rig.bone_zero_length" "A bone has zero length or non-finite endpoints.",
    RigExists "rig.exists" "A rig already has this ID.",
    RigInvalidValue "rig.invalid_value" "A rig, weight edit, or bone pose value is invalid.",
    RigLimitExceeded "rig.limit_exceeded" "A rig bone count or skin vertex limit was exceeded.",
    RigNotFound "rig.not_found" "No rig has this ID.",
    RigParentCycle "rig.parent_cycle" "The bone parent relationship forms a cycle.",
    RigScaleUnsupported "rig.scale_unsupported" "Dual quaternion skinning does not support non-uniform bone scale.",
    RigWeightsFallback "rig.weights_fallback" "A mesh component had no visible bones and fell back to smooth distance weights.",
    SaveChecksumMismatch "save.checksum_mismatch" "The save file checksum does not match its contents.",
    SaveExists "save.exists" "The save output file already exists and overwrite was not set.",
    SaveProjectMismatch "save.project_mismatch" "The save file belongs to a different project or revision.",
    SaveTooLarge "save.too_large" "The save file exceeds the 64 MiB size limit.",
    SaveTruncated "save.truncated" "The save file is truncated or has an invalid framing length.",
    SaveVersionUnsupported "save.version_unsupported" "The save file schema version is newer than this program supports.",
    RoadInvalidParameter "road.invalid_parameter" "A road parameter, ID, or control point list is invalid.",
    RoadNotFound "road.not_found" "No road has this ID.",
    SceneHasChildren "scene.has_children" "The entity has children, and the call does not delete them.",
    SceneInUse "scene.in_use" "Something refers to the entity or collection, or a door sets its rotation.",
    SceneInstanceCycle "scene.instance_cycle" "The collection would contain an instance of itself.",
    SceneInvalid "scene.invalid" "The document would break a rule of the scene format.",
    SceneParentCycle "scene.parent_cycle" "The new parent is the entity or below it.",
    SceneUnrepresentableTransform "scene.unrepresentable_transform" "No translation, rotation and scale keep the world placement.",
    SchemaUnsupportedVersion "schema.unsupported_version" "The project has a schema version that this program cannot read.",
    SchemaVersionMismatch "schema.version_mismatch" "The projects have different schema versions.",
    ScriptForbiddenImport "script.forbidden_import" "The WASM module imports a function outside the permitted formora host module.",
    ScriptFuelExhausted "script.fuel_exhausted" "Script execution exceeded the per-call fuel limit.",
    ScriptInvalidModule "script.invalid_module" "The WASM or WAT module is malformed or missing required exports.",
    ScriptMemoryLimit "script.memory_limit" "The WASM module attempted to use or grow linear memory beyond 16 MiB.",
    ScriptTooLarge "script.too_large" "The script source or module exceeds the 4 MiB limit.",
    ScriptTrap "script.trap" "Script execution trapped or wrote an invalid value.",
    SculptInvalidValue "sculpt.invalid_value" "A sculpt brush, stroke, radius, strength, spacing, mask, detail size, voxel size, or multires level is invalid or out of range.",
    SculptLimitExceeded "sculpt.limit_exceeded" "A sculpt stroke point count, dab count, multires level, voxel grid, or mesh element limit was exceeded.",
    SculptMultiresConflict "sculpt.multires_conflict" "Dynamic topology, voxel remesh, or mismatched topology conflicts with a mesh's multiresolution hierarchy.",
    SculptNoEffect "sculpt.no_effect" "The sculpt stroke did not move any vertices or change any edges.",
    SequenceAlreadyExists "sequence.already_exists" "A sequence already has this ID.",
    SequenceDuplicateCut "sequence.duplicate_cut" "Two camera cuts fall on the same frame.",
    SequenceInvalidRange "sequence.invalid_range" "A sequence frame rate, frame count, or frame index is out of range.",
    SequenceNestingTooDeep "sequence.nesting_too_deep" "Sub-sequence shots may only be nested one level deep without cycles.",
    SequenceNotFound "sequence.not_found" "No sequence has this ID.",
    ServeAddressInUse "serve.address_in_use" "The socket path is already in use.",
    ServeBusy "serve.busy" "The server has reached its connection or in-flight request limit.",
    ShapekeyLimitExceeded "shapekey.limit_exceeded" "A mesh exceeded the shape key limit.",
    ShapekeyNameConflict "shapekey.name_conflict" "A shape key with this name already exists on the mesh.",
    ShapekeyNotFound "shapekey.not_found" "No shape key with this name exists on the mesh.",
    ShapekeyStale "shapekey.stale" "The mesh topology changed after shape keys were created.",
    ShapekeyValueNotFinite "shapekey.value_not_finite" "A shape key value, bound or delta is not finite.",
    ShapekeyValueOutOfRange "shapekey.value_out_of_range" "A shape key value is outside its permitted range.",
    ShapekeyVertexCountMismatch "shapekey.vertex_count_mismatch" "The target mesh topology or vertex count does not match the basis mesh.",
    ShapekeyVertexOutOfRange "shapekey.vertex_out_of_range" "A vertex index is outside the basis mesh.",
    SimCacheBudgetExceeded "sim.cache_budget_exceeded" "The simulation cache exceeded its byte budget.",
    SimCacheCorrupt "sim.cache_corrupt" "A simulation cache file is missing, truncated, or damaged.",
    SimCacheNotFound "sim.cache_not_found" "No simulation cache has this ID.",
    SimCacheStale "sim.cache_stale" "The scene or simulation parameters changed after the cache was baked.",
    SimFrameMissing "sim.frame_missing" "The requested frame is not present in the simulation cache.",
    SoftbodyInvalidValue "softbody.invalid_value" "A soft-body parameter or entity configuration is invalid or out of range.",
    SoftbodyLimitExceeded "softbody.limit_exceeded" "The soft-body internal lattice exceeds the 100,000 vertex limit.",
    SoftbodyNonManifold "softbody.non_manifold" "The mesh is open, non-manifold, degenerate, or has zero enclosed volume.",
    SoftbodyNotFound "softbody.not_found" "No soft-body component exists on this entity.",
    SkyInvalidParameter "sky.invalid_parameter" "A sky, time, atmosphere, cloud, fog, weather, or bake parameter is invalid.",
    StateMachineInvalidCondition "state_machine.invalid_condition" "A state machine transition condition is invalid.",
    StateMachineUnknownState "state_machine.unknown_state" "A state machine references a state that does not exist.",
    TerrainExists "terrain.exists" "A terrain with this ID already exists.",
    TerrainInvalidParameter "terrain.invalid_parameter" "A terrain parameter, layer name, PNG heightmap, or rule is invalid.",
    TerrainLimitExceeded "terrain.limit_exceeded" "A terrain erosion iteration or droplet count exceeded its limit.",
    TerrainNotFound "terrain.not_found" "No terrain has this ID.",
    TerrainOutOfBounds "terrain.out_of_bounds" "A query point lies outside the terrain bounds.",
    TerrainTooLarge "terrain.too_large" "The terrain grid exceeds the maximum sample count per side.",
    TextInvalidFont "text.invalid_font" "The TrueType font file is missing, unreadable, or malformed.",
    TextMissingGlyph "text.missing_glyph" "The font does not contain a glyph for a requested character.",
    TextureDecodeFailed "texture.decode_failed" "The texture file is corrupt, truncated, or cannot be decoded.",
    TextureExists "texture.exists" "A texture asset already has this ID.",
    TextureInvalidValue "texture.invalid_value" "A texture parameter, sampler option, UV coordinate, mip level, or procedural spec is invalid.",
    TextureNotFound "texture.not_found" "No texture asset has this ID.",
    TextureSizeLimit "texture.size_limit" "Texture dimensions or decoded byte size exceed the permitted limit.",
    TextureUdimMissing "texture.udim_missing" "A UDIM pattern is missing tile 1001 or has a gap in its tile sequence.",
    TrackingClipExists "tracking.clip_exists" "A tracking clip already has this ID.",
    TrackingClipNotFound "tracking.clip_not_found" "No tracking clip has this ID.",
    TrackingDegenerateMotion "tracking.degenerate_motion" "The camera motion has insufficient translation parallax (stationary or pure rotation).",
    TrackingHighReprojectionError "tracking.high_reprojection_error" "Mean inlier reprojection error exceeded 2.0 pixels.",
    TrackingInvalidParameter "tracking.invalid_parameter" "A tracking parameter, track coordinate, or frame index is invalid.",
    TrackingNotEnoughTracks "tracking.not_enough_tracks" "At least 8 valid tracks spanning 2 or more frames are required to solve camera motion.",
    TrackingNotSolved "tracking.not_solved" "The tracking clip has no camera solution yet; run tracking.solve first.",
    TransformSingular "transform.singular" "The transform matrix is singular and cannot be inverted.",
    TriggerInvalidShape "trigger.invalid_shape" "A trigger volume has an unknown shape or invalid dimensions.",
    UiDuplicateId "ui.duplicate_id" "Two nodes in a UI document share the same ID.",
    UiInvalidSize "ui.invalid_size" "The UI viewport width or height is outside 1 to 8192 pixels.",
    UiMissingGlyph "ui.missing_glyph" "One or more characters are absent from the active UI font.",
    UiNotInteractable "ui.not_interactable" "The button node is hidden, disabled, or not a button and cannot be pressed.",
    UiTooDeep "ui.too_deep" "The UI node tree exceeds the maximum nesting depth of 32.",
    UiUnknownNode "ui.unknown_node" "A UI node has an unknown kind or references a missing UI document or node.",
    UiUnknownVariable "ui.unknown_variable" "A UI binding references a game variable that does not exist.",
    UsdCornerColorsNotShaded "usd.corner_colors_not_shaded" "The corner colors are in the file, but its material does not use them.",
    UsdIgnored "usd.ignored" "The file does not hold this part of the scene.",
    UsdInvalidRequest "usd.invalid_request" "The list of entities is empty.",
    UsdOutputExists "usd.output_exists" "The output exists and overwrite is not true.",
    UsdOutputIsSource "usd.output_is_source" "The output is the project itself.",
    UsdParseError "usd.parse_error" "The USD file has a syntax or structure error.",
    UsdUnsafePath "usd.unsafe_path" "A member path inside the USDZ archive leaves the root.",
    UsdUnsupportedFeature "usd.unsupported_feature" "The USD file uses a prim or attribute that is not supported.",
    UsdUnsupportedFormat "usd.unsupported_format" "The file format is not supported (only .usda and .usdz are supported).",
    UsdValueOutOfRange "usd.value_out_of_range" "A number is too large for a USD float.",
    UsdWriteFailed "usd.write_failed" "The file system refused the write.",
    UvIslandNotFound "uv.island_not_found" "No UV island has this index on the mesh.",
    UvLayerNotFound "uv.layer_not_found" "The mesh has no corner Vec2 UV layer with this name.",
    UvNeedsSeam "uv.needs_seam" "A closed surface component has no seam or boundary loop to cut it open.",
    UvNonManifold "uv.non_manifold" "An edge has more than two incident face sides or inconsistent winding.",
    ViewNoDisplay "view.no_display" "No display server is available to open the view window.",
    VolumeInvalid "volume.invalid" "An implicit volume definition or parameter is invalid or out of range.",
    VolumeLimitExceeded "volume.limit_exceeded" "The implicit volume grid exceeds the 512^3 voxel limit.",
    WaterInvalidParameter "water.invalid_parameter" "A water body parameter, ID, bounds, or spline is invalid.",
    WaterNotFound "water.not_found" "No water body has this ID.",
    WaterUphill "water.uphill" "A river spline rises in elevation along the downstream flow direction.",
    WaterWaveTooSteep "water.wave_too_steep" "Water wave steepness or amplitude would cause wave self-intersection.",
    WorldBudgetTooSmall "world.budget_too_small" "The streaming memory budget is smaller than the minimum required resident bytes.",
    WorldInvalidParameter "world.invalid_parameter" "A world streaming or HLOD parameter is invalid or out of range.",
    WorldLocalExtent "world.local_extent" "A mesh has local coordinates exceeding 8192 m or cell-relative f32 error exceeds the threshold.",
    WorldNotPartitioned "world.not_partitioned" "The project has not been partitioned yet.",
    WorldOutOfBounds "world.out_of_bounds" "A world coordinate is non-finite or exceeds ±1e8 m per axis.",
    WorldPartitionStale "world.partition_stale" "Scene, terrain, or PCG content changed after world partitioning.",
    VideoCorrupt "video.corrupt" "The video file is missing, truncated, or malformed.",
    VideoTooLarge "video.too_large" "The video output would exceed the 2 GiB AVI size limit.",
    VideoUnsupportedCodec "video.unsupported_codec" "The video codec is not supported (use mjpeg or png).",
}

impl Code {
    /// The code with this name. A module that already has its own list of codes uses it.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|code| code.as_str() == name)
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for Code {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// Why an operation failed. The project is then unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Error {
    pub code: Code,
    /// What is wrong, with the name of the element.
    pub message: String,
    /// JSON Pointer to the field of the input. Empty for the whole input or for something else.
    pub path: String,
    /// What the caller can do. Empty when the message says it.
    pub hint: String,
    /// Values that a program can read. Only some errors have them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Map<String, Value>>,
}

impl Error {
    pub fn new(code: Code, path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            path: path.into(),
            hint: String::new(),
            details: None,
        }
    }

    #[must_use]
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = hint.into();
        self
    }

    #[must_use]
    pub fn details(mut self, details: Map<String, Value>) -> Self {
        self.details = Some(details);
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Error {}

/// The longest name that a message repeats or that is compared with others. Input is untrusted.
const MAX_SHOWN: usize = 128;

/// The most characters of a message that the rules of the scene format make. It can have several names.
const MAX_MESSAGE: usize = 1000;

/// The start of a text, and the mark of what is left out.
fn cut(text: &str, max: usize) -> (&str, &'static str) {
    match text.char_indices().nth(max) {
        Some((end, _)) => (&text[..end], "..."),
        None => (text, ""),
    }
}

/// A name from the input as a message shows it: in quotes and never very long.
pub fn quoted(name: &str) -> String {
    let (name, more) = cut(name, MAX_SHOWN);
    format!("{name:?}{more}")
}

/// Like [`quoted`] without the quotes, for the messages that old commands also print.
pub fn shortened(name: &str) -> String {
    let (name, more) = cut(name, MAX_SHOWN);
    format!("{name}{more}")
}

/// A whole message whose names were not shortened one by one.
pub(crate) fn shortened_message(message: &str) -> String {
    let (message, more) = cut(message, MAX_MESSAGE);
    format!("{message}{more}")
}

/// A hint with up to three names that are close to a wrong one. Empty if none is close.
pub fn did_you_mean<'a>(wrong: &str, names: impl IntoIterator<Item = &'a str>) -> String {
    let length = wrong.chars().count();
    if length > MAX_SHOWN {
        return String::new();
    }
    let limit = (length / 3).max(2);
    let mut close: Vec<_> = names
        .into_iter()
        .map(|name| (distance(wrong, name), name))
        .filter(|(distance, name)| *distance <= limit && *distance < name.chars().count())
        .collect();
    close.sort_unstable();
    let names: Vec<_> = close.iter().take(3).map(|(_, name)| *name).collect();
    if names.is_empty() {
        String::new()
    } else {
        format!("did you mean {}?", names.join(" or "))
    }
}

/// How many characters have to be added, removed or replaced to turn `a` into `b`.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let replaced = diagonal + usize::from(x != *y);
            diagonal = row[j + 1];
            row[j + 1] = replaced.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}
