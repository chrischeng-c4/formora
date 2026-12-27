"""The crates of docs/architecture.md: who depends on whom, and what each crate may contain."""
import json
from pathlib import Path
import re
import subprocess
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]
# The Formora crates that each crate may use, for a build, a test or a build script.
ALLOWED = {
    'formora-core': set(),
    'formora-mesh': {'formora-core'},
    'formora-anim': {'formora-core'},
    'formora-media': {'formora-core', 'formora-anim', 'formora-render', 'formora-audio'},
    'formora-audio': {'formora-core'},
    'formora-io': {'formora-core', 'formora-mesh'},
    'formora-render': {'formora-core', 'formora-mesh'},
    'formora-physics': {'formora-core', 'formora-mesh'},
    'formora-world': {'formora-core', 'formora-mesh'},
    'formora-plugin': {'formora-core'},
    'formora-game': {'formora-core', 'formora-mesh', 'formora-physics', 'formora-audio'},
    'formora': {'formora-core', 'formora-game', 'formora-mesh', 'formora-io', 'formora-anim', 'formora-media', 'formora-physics', 'formora-plugin', 'formora-render', 'formora-world', 'formora-audio'},
}
WINDOW_AND_GPU = {'wgpu', 'winit', 'pollster', 'arboard'}


def metadata(*options):
    command = ['cargo', 'metadata', '--format-version', '1', '--locked', *options]
    result = subprocess.run(command, cwd=ROOT, capture_output=True, encoding='utf-8', timeout=120)
    if result.returncode != 0:
        raise AssertionError(result.stderr)
    return json.loads(result.stdout)


def members(data):
    return {p['name']: p for p in data['packages'] if p['id'] in data['workspace_members']}


def reached(data, name):
    """The packages that a build of `name` compiles, without its tests."""
    nodes = {node['id']: node for node in data['resolve']['nodes']}
    names = {p['id']: p['name'] for p in data['packages']}
    found, open_ids = set(), [members(data)[name]['id']]
    while open_ids:
        for dependency in nodes[open_ids.pop()]['deps']:
            used = any(kind['kind'] != 'dev' for kind in dependency['dep_kinds'])
            if used and dependency['pkg'] not in found:
                found.add(dependency['pkg'])
                open_ids.append(dependency['pkg'])
    return {names[i] for i in found}


def toml(path):
    return tomllib.loads(path.read_text(encoding='utf-8'))


def public_signatures(text):
    """Each `pub` line, with the whole of a function signature and of an enum."""
    lines = text.splitlines()
    for start, line in enumerate(lines):
        stripped = line.strip()
        if not stripped.startswith('pub ') or stripped.startswith(('pub use ', 'pub mod ')):
            continue
        end = start
        if re.match(r'pub (const )?fn ', stripped):
            while not lines[end].rstrip().endswith(('{', ';')):
                end += 1
        elif stripped.startswith('pub enum '):
            closing = line[:len(line) - len(line.lstrip())] + '}'
            while lines[end] != closing:
                end += 1
        yield ' '.join(part.strip() for part in lines[start:end + 1])


class Crates(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.data = metadata('--all-features')
        cls.members = members(cls.data)

    def crate(self, name):
        self.assertIn(name, set(self.members), 'the workspace has no such crate')
        return self.members[name]

    def manifest(self, name):
        return toml(Path(self.crate(name)['manifest_path']))

    def sources(self, name):
        files = sorted(Path(self.crate(name)['manifest_path']).parent.joinpath('src').rglob('*.rs'))
        self.assertTrue(files, f'{name} has no code')
        return {file.relative_to(ROOT).as_posix(): file.read_text(encoding='utf-8') for file in files}

    def test_each_crate_is_in_its_folder(self):
        for name in ALLOWED:
            with self.subTest(name):
                manifest = Path(self.crate(name)['manifest_path'])
                self.assertEqual(manifest, ROOT / 'crates' / name / 'Cargo.toml')

    def test_the_root_has_no_package_and_no_sources(self):
        self.assertNotIn('package', toml(ROOT / 'Cargo.toml'))
        self.assertFalse((ROOT / 'src').exists())

    def test_formora_dependencies_point_down(self):
        for name, allowed in ALLOWED.items():
            with self.subTest(name):
                used = {d['name'] for d in self.crate(name)['dependencies']}
                self.assertLessEqual({n for n in used if n.startswith('formora')}, allowed)

    def test_core_reaches_no_formora_crate_window_or_gpu(self):
        self.crate('formora-core')
        found = reached(self.data, 'formora-core')
        self.assertIn('serde', found)
        self.assertEqual(found & WINDOW_AND_GPU, set())
        self.assertEqual({name for name in found if name.startswith('formora')}, set())

    def test_mesh_reaches_no_window_or_gpu(self):
        self.crate('formora-mesh')
        self.assertEqual(reached(self.data, 'formora-mesh') & WINDOW_AND_GPU, set())

    def test_anim_reaches_no_window_or_gpu(self):
        self.crate('formora-anim')
        self.assertEqual(reached(self.data, 'formora-anim') & WINDOW_AND_GPU, set())

    def test_media_reaches_no_window_or_gpu(self):
        self.crate('formora-media')
        self.assertEqual(reached(metadata(), 'formora-media') & WINDOW_AND_GPU, set())

    def test_audio_reaches_no_window_or_gpu(self):
        self.crate('formora-audio')
        self.assertEqual(reached(self.data, 'formora-audio') & WINDOW_AND_GPU, set())

    def test_io_reaches_no_window_or_gpu(self):
        self.crate('formora-io')
        self.assertEqual(reached(self.data, 'formora-io') & WINDOW_AND_GPU, set())

    def test_physics_reaches_no_window_or_gpu(self):
        self.crate('formora-physics')
        self.assertEqual(reached(self.data, 'formora-physics') & WINDOW_AND_GPU, set())

    def test_world_reaches_no_window_or_gpu(self):
        self.crate('formora-world')
        self.assertEqual(reached(self.data, 'formora-world') & WINDOW_AND_GPU, set())

    def test_plugin_reaches_no_window_or_gpu(self):
        self.crate('formora-plugin')
        self.assertEqual(reached(self.data, 'formora-plugin') & WINDOW_AND_GPU, set())

    def test_physics_uses_the_deterministic_math_of_its_library(self):
        names = {p['id']: p['name'] for p in self.data['packages']}
        features = {names[node['id']]: node['features'] for node in self.data['resolve']['nodes']}
        for name in ['rapier3d-f64', 'parry3d-f64']:
            with self.subTest(name):
                self.assertIn(name, reached(self.data, 'formora-physics'))
                self.assertIn('enhanced-determinism', features[name])

    def test_physics_calls_no_system_trigonometry(self):
        # The system sine differs between platforms, and saved values must not.
        for path, text in self.sources('formora-physics').items():
            with self.subTest(path):
                self.assertIsNone(re.search(r'(\.|f64::)(sin|cos|sin_cos|tan|asin|acos|atan2?|powf|exp|ln)\(', text))

    def test_public_physics_types_do_not_name_the_library(self):
        # So that the library can be replaced.
        for path, text in self.sources('formora-physics').items():
            imports = re.findall(r'^\s*use\s+(?:rapier3d_f64|parry3d_f64|nalgebra)\b([^;]*);', text, re.M)
            with self.subTest(path=path):
                # A glob hides which names come from the library.
                self.assertNotIn('*', ''.join(imports))
            # Types have capitals. `Result` of this crate is not one of the library.
            names = set(re.findall(r'\b[A-Z]\w*', ''.join(imports))) - {'Result'}
            library = '|'.join(['rapier', 'parry', 'nalgebra', 'na::', *(rf'\b{name}\b' for name in names)])
            for signature in public_signatures(text):
                with self.subTest(path=path, signature=signature):
                    self.assertIsNone(re.search(library, signature))

    def test_all_features_reach_the_window_and_the_gpu(self):
        # Without this, a wrong walk over the graph would pass the tests above.
        self.assertLessEqual(WINDOW_AND_GPU, reached(self.data, 'formora'))

    def test_a_build_without_features_has_no_window_or_gpu(self):
        data = metadata()
        self.assertEqual(reached(data, 'formora') & WINDOW_AND_GPU, set())

    def test_the_binary_keeps_its_features(self):
        features = self.crate('formora')['features']
        self.assertEqual(features['default'], [])
        self.assertIn('render', features['preview'])
        self.assertIn('render', features)

    def test_package_rules_hold_for_each_crate(self):
        for name in ALLOWED:
            with self.subTest(name):
                crate = self.crate(name)
                self.assertEqual(crate['rust_version'], '1.85')
                self.assertEqual(crate['edition'], '2024')
                self.assertEqual(crate['license'], 'MIT')
                self.assertEqual(crate['publish'], [])
                self.assertEqual(self.manifest(name).get('lints'), {'workspace': True})

    def test_the_shared_lints_forbid_unsafe_code(self):
        lints = toml(ROOT / 'Cargo.toml')['workspace'].get('lints', {})
        self.assertEqual(lints.get('rust', {}).get('unsafe_code'), 'forbid')

    def test_versions_are_stated_once(self):
        for name in ALLOWED:
            manifest = self.manifest(name)
            for table in ['dependencies', 'dev-dependencies', 'build-dependencies']:
                for dependency, value in manifest.get(table, {}).items():
                    with self.subTest(crate=name, dependency=dependency):
                        self.assertIsInstance(value, dict)
                        self.assertIs(value.get('workspace'), True)

    def test_only_the_binary_reads_arguments_or_opens_a_window(self):
        for name in ALLOWED.keys() - {'formora'}:
            for path, text in self.sources(name).items():
                for word in ['env::args', 'EventLoop', 'create_window']:
                    with self.subTest(path=path, word=word):
                        self.assertNotIn(word, text)

    def test_no_crate_includes_files_of_a_crate_above_it(self):
        # Such a file rebuilds the lower crate, and all crates above it, at each edit.
        for name, allowed in ALLOWED.items():
            for path, text in self.sources(name).items():
                for other in re.findall(r'(?:\.\./|crates/)(formora[a-z-]*)/', text):
                    with self.subTest(path=path, other=other):
                        self.assertIn(other, allowed | {name})


class Paths(unittest.TestCase):
    def test_source_files_named_in_the_docs_exist(self):
        # Evidence and verification reports name the files of their own time.
        documents = [*(ROOT / 'docs').glob('*.md'), *(ROOT / 'docs/parity').iterdir()]
        named = {}
        for document in documents:
            text = document.read_text(encoding='utf-8')
            for path in re.findall(r'(?<![\w/.-])(?:crates/[\w-]+/)?src/[\w./-]*\w', text):
                named.setdefault(path, document.name)
        self.assertTrue(named)
        for path, document in sorted(named.items()):
            with self.subTest(path=path, document=document):
                self.assertTrue((ROOT / path).exists())

    def test_verification_checks_each_feature_set_and_each_crate_alone(self):
        script = (ROOT / 'scripts/verify.sh').read_text(encoding='utf-8')
        self.assertRegex(script, r'all_lanes=\([^)]*\bfeatures\b')
        lane = script[script.index('lane_features()'):].split('\n}')[0]
        for option in ['--no-default-features', '--features render', '--features preview',
                       'formora-core', 'formora-audio', 'formora-mesh', 'formora-anim', 'formora-media', 'formora-io', 'formora-render',
                       'formora-physics', 'formora-world', 'formora-plugin', 'formora-game']:
            with self.subTest(option):
                self.assertIn(option, lane)


if __name__ == '__main__':
    unittest.main()
