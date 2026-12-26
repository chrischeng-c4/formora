//! One call as every frontend makes it. What surrounds [`Registry::run`] stands here once,
//! for the command line, MCP and `serve`.
use crate::batch;
use crate::changes;
use crate::delta::{self, IncrementalPatch, SceneUndo};
use crate::error::{Code, Error};
use crate::operation::{
    Effect, Project, ProjectUse, Registry, Result, Warning, next_revision, scene_invalid,
};
use crate::project::{Folder, NewAssets, document, history::History};
use crate::scene::Scene;
use crate::schema;
use serde_json::{Value, json};
use std::path::Path;

/// What a caller can ask of any operation, besides its input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    /// Report the changes and give nothing to save.
    pub dry_run: bool,
    /// Fail with `revision.conflict` if the project has another revision.
    pub expect_revision: Option<u64>,
}

/// A call that succeeded.
#[derive(Debug, Clone, PartialEq)]
pub struct Completed {
    /// The scene to save. `None` if the call changes nothing or was a dry run.
    pub scene: Option<Scene>,
    /// The assets that go with the scene, besides its meshes.
    pub assets: NewAssets,
    /// The documents before and after a change. Populated for full-diff fallback or new projects.
    pub(crate) documents: Option<[Value; 2]>,
    /// Precomputed incremental patch when the edit tracked its delta.
    pub(crate) patch: Option<IncrementalPatch>,
    /// What can be undone after an undo or redo. Any other edit adds a step.
    pub(crate) history: Option<History>,
    /// The revision of the project after the call. `None` without a project.
    pub revision: Option<u64>,
    /// What [`crate::changes::between`] finds. `None` without a project.
    pub changes: Option<Value>,
    pub result: Value,
    pub warnings: Vec<Warning>,
}

fn unsupported(message: String) -> Error {
    Error::new(Code::InputUnsupported, "", message)
}

impl Registry {
    /// Runs an operation with the options of the caller. Nothing is saved.
    pub fn call(
        &self,
        name: &str,
        input: Value,
        project: Option<Project>,
        options: Options,
    ) -> Result<Completed> {
        let mut completed = self.complete(name, input, project, options)?;
        if options.dry_run {
            completed.scene = None;
            completed.assets = NewAssets::new();
            completed.documents = None;
            completed.patch = None;
            completed.history = None;
        }
        Ok(completed)
    }

    /// [`Registry::call`] that also gives the scene of a dry run, for the checks of a save.
    pub(crate) fn complete(
        &self,
        name: &str,
        input: Value,
        project: Option<Project>,
        options: Options,
    ) -> Result<Completed> {
        let operation = self.find(name)?;
        let is_new = operation.project() == ProjectUse::New;
        let without_project = is_new || operation.project() == ProjectUse::None;
        let project = project.filter(|_| !without_project);
        if options.dry_run && operation.effect() == Effect::External {
            let message = format!("{name} writes files by its nature and has no dry run");
            return Err(unsupported(message));
        }
        if let Some(expected) = options.expect_revision {
            if is_new {
                let message = format!("{name} makes a project, so there is no revision before it");
                return Err(unsupported(message));
            }
            if without_project {
                let message = format!("{name} takes no project, so it expects no revision");
                return Err(unsupported(message));
            }
            let current = project.map(|project| project.scene.revision);
            if let Some(current) = current.filter(|current| *current != expected) {
                let message = format!("the project has the revision {current}, not {expected}");
                return Err(Error::new(Code::RevisionConflict, "", message)
                    .hint("read the project again before you repeat the call"));
            }
        }
        let outcome = self.run_with_dry_run(name, input, project, options.dry_run)?;
        let nothing = Scene::default();
        // A new project is compared with an empty one.
        let before = project.map(|project| project.scene);
        let before = before.or(is_new.then_some(&nothing));
        let documents = before.zip(outcome.scene.as_ref());
        // A document has the names of its meshes, so their content is not compared.
        let documents = documents.map(|(before, after)| [before, after].map(document::of));
        let changes = before.map(|_| match &documents {
            Some([before, after]) => changes::between(before, after),
            None => json!({}),
        });
        let after = outcome.scene.as_ref();
        // A dry run leaves the project at its revision.
        let after = after.filter(|_| is_new || !options.dry_run);
        let revision = after.or(before).map(|scene| scene.revision);
        Ok(Completed {
            assets: outcome.assets,
            documents,
            patch: None,
            history: outcome.history,
            scene: outcome.scene,
            revision,
            changes,
            result: outcome.result,
            warnings: outcome.warnings,
        })
    }

    /// Runs a tracked edit or `batch.run` directly on `scene` with zero full-scene clones.
    ///
    /// Returns `Ok(None)` if the operation should take the standard `complete` path (e.g.
    /// queries, external ops, `project.init`, `history.undo`/`redo`, or unsupported options).
    #[expect(clippy::too_many_arguments, reason = "internal fast-path entry")]
    pub(crate) fn complete_owned(
        &self,
        name: &str,
        input: Value,
        scene: &mut Scene,
        project_path: &Path,
        folder: Option<&Folder>,
        options: Options,
        take_scene: bool,
    ) -> Option<Result<Completed>> {
        let operation = self.find(name).ok()?;
        let is_batch = self.is_batch(operation);
        let is_edit = self.is_edit_op(operation);
        if (!is_batch && !is_edit) || operation.project() != ProjectUse::Required {
            return None;
        }
        if let Some(expected) = options.expect_revision {
            if scene.revision != expected {
                let message = format!(
                    "the project has the revision {}, not {expected}",
                    scene.revision
                );
                return Some(Err(Error::new(Code::RevisionConflict, "", message)
                    .hint("read the project again before you repeat the call")));
            }
        }
        if let Err(err) = schema::check(operation.input_schema_ref(), &input) {
            return Some(Err(err));
        }
        if let Err(err) = scene.validate().map_err(scene_invalid) {
            return Some(Err(err));
        }
        let base_revision = scene.revision;
        let mut undo = SceneUndo::default();
        let mut assets = NewAssets::new();
        let mut warnings = Vec::new();
        let exec = if is_batch {
            batch::run_tracked(
                self,
                input,
                scene,
                &mut undo,
                Some(project_path),
                folder,
                &mut assets,
                &mut warnings,
            )
        } else {
            self.apply_tracked(
                operation,
                input,
                scene,
                &mut undo,
                Some(project_path),
                folder,
                &mut assets,
                &mut warnings,
                options.dry_run,
            )
            .and_then(|(result, edited)| {
                if edited {
                    scene.revision = next_revision(base_revision)?;
                }
                Ok((result, edited))
            })
        };
        let (result, edited) = match exec {
            Ok(pair) => pair,
            Err(err) => {
                undo.rollback(scene);
                scene.revision = base_revision;
                return Some(Err(err));
            }
        };
        if !edited {
            return Some(Ok(Completed {
                assets,
                documents: None,
                patch: None,
                history: None,
                scene: None,
                revision: Some(base_revision),
                changes: Some(json!({})),
                result,
                warnings,
            }));
        }
        let revision = scene.revision;
        if undo.delta.full {
            // Fallback: an op touched raw `&mut Scene`.
            let before_scene = undo.full_backup.take().expect("full backup captured");
            let before_doc = document::of(&before_scene);
            let after_doc = document::of(scene);
            let changes_val = changes::between(&before_doc, &after_doc);
            let out_scene = if options.dry_run {
                *scene = before_scene;
                scene.revision = base_revision;
                None
            } else if take_scene {
                Some(std::mem::take(scene))
            } else {
                Some(scene.clone())
            };
            return Some(Ok(Completed {
                assets: if options.dry_run {
                    NewAssets::new()
                } else {
                    assets
                },
                documents: (!options.dry_run).then_some([before_doc, after_doc]),
                patch: None,
                history: None,
                scene: out_scene,
                revision: Some(if options.dry_run {
                    base_revision
                } else {
                    revision
                }),
                changes: Some(changes_val),
                result,
                warnings,
            }));
        }
        let inc = delta::build_patch(&undo, scene);
        let changes_val = inc.changes.clone();
        if options.dry_run {
            undo.rollback(scene);
            scene.revision = base_revision;
            return Some(Ok(Completed {
                assets: NewAssets::new(),
                documents: None,
                patch: None,
                history: None,
                scene: None,
                revision: Some(base_revision),
                changes: Some(changes_val),
                result,
                warnings,
            }));
        }
        let out_scene = if take_scene {
            Some(std::mem::take(scene))
        } else {
            Some(scene.clone())
        };
        Some(Ok(Completed {
            assets,
            documents: None,
            patch: Some(inc),
            history: None,
            scene: out_scene,
            revision: Some(revision),
            changes: Some(changes_val),
            result,
            warnings,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_registry() -> Registry {
        let mut r = Registry::new();
        crate::operations::register(&mut r).unwrap();
        r
    }

    #[test]
    fn complete_owned_covers_dry_run_take_scene_and_fallback() {
        let r = test_registry();
        let path = Path::new("/tmp/formora-call-test");
        let mut scene = Scene::default();

        // Tracked edit with dry_run = true leaves scene unchanged and returns base revision.
        let dry = Options {
            dry_run: true,
            expect_revision: Some(0),
        };
        let done = r
            .complete_owned(
                "scene.create",
                json!({"id": "c", "kind": "cube"}),
                &mut scene,
                path,
                None,
                dry,
                false,
            )
            .unwrap()
            .unwrap();
        assert!(done.scene.is_none());
        assert_eq!(done.revision, Some(0));
        assert!(scene.entities.is_empty());

        // Tracked edit with take_scene = false clones after scene and leaves in-place updated.
        let done = r
            .complete_owned(
                "scene.create",
                json!({"id": "c", "kind": "cube"}),
                &mut scene,
                path,
                None,
                Options::default(),
                false,
            )
            .unwrap()
            .unwrap();
        assert_eq!(done.revision, Some(1));
        assert!(done.scene.is_some());
        assert!(scene.entities.contains_key("c"));

        // Full-fallback edit (scene.delete calls cx.scene_mut()) with dry_run = true rolls back.
        let done = r
            .complete_owned(
                "scene.delete",
                json!({"id": "c"}),
                &mut scene,
                path,
                None,
                Options {
                    dry_run: true,
                    expect_revision: None,
                },
                false,
            )
            .unwrap()
            .unwrap();
        assert!(done.scene.is_none());
        assert_eq!(done.revision, Some(1));
        assert!(scene.entities.contains_key("c"));

        // Full-fallback edit with take_scene = false commits cleanly.
        let done = r
            .complete_owned(
                "scene.delete",
                json!({"id": "c"}),
                &mut scene,
                path,
                None,
                Options::default(),
                false,
            )
            .unwrap()
            .unwrap();
        assert_eq!(done.revision, Some(2));
        assert!(!scene.entities.contains_key("c"));
        assert!(done.documents.is_some());

        // Query-only batch returns `edited = false` and leaves revision unchanged.
        let done = r
            .complete_owned(
                "batch.run",
                json!({"operations": [{"operation": "scene.query", "input": {}}]}),
                &mut scene,
                path,
                None,
                Options::default(),
                true,
            )
            .unwrap()
            .unwrap();
        assert_eq!(done.revision, Some(2));
        assert!(done.scene.is_none());
        assert_eq!(done.changes, Some(json!({})));

        // Non-edit query returns None (falls back to standard `complete`).
        assert!(
            r.complete_owned(
                "scene.query",
                json!({}),
                &mut scene,
                path,
                None,
                Options::default(),
                true,
            )
            .is_none()
        );
    }
}
