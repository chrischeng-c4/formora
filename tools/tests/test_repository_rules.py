"""The source and dependency rules of docs/provenance.md, and the removal of compat/."""
import importlib.util
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
CHECKER = ROOT / 'scripts/check-licenses.py'
spec = importlib.util.spec_from_file_location('check_licenses', CHECKER)
licenses = importlib.util.module_from_spec(spec)
spec.loader.exec_module(licenses)

# Joined here, so that this file does not fail the check that it tests.
SPDX = 'SPDX-License-' + 'Identifier: '
BLENDER = 'Blender ' + 'Authors'


def run(*command, cwd):
    return subprocess.run(command, cwd=cwd, capture_output=True, text=True, timeout=60)


def bash(cwd):
    # which() honours PATH. A bare "bash" on Windows can start another shell.
    return run(shutil.which('bash'), 'scripts/check-provenance.sh', cwd=cwd)


class Provenance(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.repo = Path(directory.name)
        (self.repo / 'scripts').mkdir()
        shutil.copy(ROOT / 'scripts/check-provenance.sh', self.repo / 'scripts')
        run('git', 'init', '-q', cwd=self.repo)

    def plant(self, name, line):
        path = self.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f'// {line}\n', encoding='utf-8')

    def assert_rejected(self, name, line):
        self.plant(name, line)
        result = bash(self.repo)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(name, result.stderr)
        (self.repo / name).unlink()

    def test_clean_sources_pass(self):
        self.plant('src/lib.rs', SPDX + 'MIT')
        self.plant('src/shader.wgsl', 'written from the paper')
        result = bash(self.repo)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_copyleft_headers_in_rust_files_fail_and_are_named(self):
        for licence in ['GPL-2.0-or-later', 'GPL-3.0-only', 'LGPL-2.1-only', 'AGPL-3.0-only', 'MPL-2.0']:
            with self.subTest(licence):
                self.assert_rejected('src/copied.rs', SPDX + licence)

    def test_copyleft_anywhere_in_an_spdx_expression_fails(self):
        for expression in ['MIT AND GPL-3.0-only', '(GPL-2.0-only OR MIT)', 'MIT OR LGPL-2.1-only',
                           'Apache-2.0 AND (MIT OR AGPL-3.0-only)', 'MIT/MPL-2.0']:
            with self.subTest(expression):
                self.assert_rejected('src/copied.rs', SPDX + expression)

    def test_standard_header_texts_without_an_identifier_fail(self):
        # Joined like SPDX above. Long headers wrap, so each line is tried alone.
        gnu, public = 'GNU ', ' Public'
        for line in [
            f'under the terms of the {gnu}General{public} License as published by',
            f'under the terms of the {gnu}Lesser General{public}',
            f'{gnu}Affero General{public} License for more details.',
            f'the {gnu}Library General{public} License',
            f'it under the terms of the {gnu.strip()}',
            f'subject to the terms of the Mozilla{public} License, v. 2.0.',
            f'subject to the terms of the Mozilla{public}',
        ]:
            with self.subTest(line):
                self.assert_rejected('src/copied.rs', line)

    def test_blender_notice_in_a_shader_fails(self):
        self.assert_rejected('src/copied.wgsl', f'SPDX-FileCopyrightText: 2020 {BLENDER}')

    def test_tracked_files_are_checked_too(self):
        self.plant('src/copied.rs', SPDX + 'MPL-2.0')
        run('git', 'add', 'src/copied.rs', cwd=self.repo)
        self.assertEqual(bash(self.repo).returncode, 1)

    def test_no_path_is_excepted(self):
        self.assert_rejected('compat/bb025/src/copied.rs', SPDX + 'GPL-2.0-or-later')

    def test_this_repository_passes(self):
        result = bash(ROOT)
        self.assertEqual(result.returncode, 0, result.stderr)


class CompatRemoved(unittest.TestCase):
    def test_no_file_is_left(self):
        files = run('git', 'ls-files', '--cached', '--others', '--exclude-standard', 'compat', cwd=ROOT)
        self.assertEqual([name for name in files.stdout.splitlines() if (ROOT / name).exists()], [])

    def test_manifests_lock_files_sources_and_docs_do_not_refer_to_it(self):
        paths = [ROOT / name for name in [
            'Cargo.toml', 'Cargo.lock', 'consumers/material-headless/Cargo.toml',
            'consumers/material-headless/Cargo.lock', 'docs/material-project.md',
            'docs/material-renderer.md', 'NOTICE', 'README.md', 'protocols/material-render-v1.json']]
        sources = sorted((ROOT / 'crates').rglob('*.rs'))
        self.assertTrue(sources)
        paths += sources
        for path in paths:
            text = path.read_text(encoding='utf-8')
            for needle in ['compat/bb025', 'formora-native-bb025', 'formora_native_bb025', 'pinned bb025']:
                with self.subTest(path=path.relative_to(ROOT).as_posix(), needle=needle):
                    self.assertNotIn(needle, text)

    def test_readme_links_point_at_this_repository(self):
        text = (ROOT / 'README.md').read_text(encoding='utf-8')
        self.assertNotIn('github.com/faberline', text)
        self.assertIn('github.com/chrischeng-c4/formora', text)


class LicenceExpressions(unittest.TestCase):
    def test_permitted(self):
        for expression in [
            'MIT', 'Apache-2.0', 'BSD-2-Clause', 'BSD-3-Clause', 'ISC', 'Zlib', '0BSD',
            'CC0-1.0', 'Unlicense', 'BSL-1.0', 'Unicode-3.0', 'Apache-2.0 WITH LLVM-exception',
            'MIT OR Apache-2.0', 'MIT/Apache-2.0', 'Apache-2.0/MIT', 'GPL-3.0-only OR MIT',
            'MIT OR GPL-3.0-only', '(MIT OR Apache-2.0) AND Unicode-3.0',
            'GPL-3.0-only AND MIT OR Zlib', '((MIT))',
        ]:
            with self.subTest(expression):
                self.assertTrue(licenses.allowed(expression))

    def test_refused(self):
        for expression in [
            'GPL-3.0-only', 'GPL-2.0-or-later', 'LGPL-3.0-only', 'AGPL-3.0-only', 'MPL-2.0',
            'MIT AND GPL-3.0-only', 'MIT AND (GPL-3.0-only OR MPL-2.0)',
            'Zlib AND GPL-3.0-only OR MPL-2.0', 'GPL-2.0-only WITH Classpath-exception-2.0',
            'MIT WITH Unknown-exception', 'LicenseRef-Proprietary',
        ]:
            with self.subTest(expression):
                self.assertFalse(licenses.allowed(expression))

    def test_unreadable_expressions_are_refused(self):
        for expression in ['', ' ', 'OR', 'MIT OR', 'AND MIT', '(MIT', 'MIT)', 'MIT Apache-2.0',
                           'MIT WITH', '()', '(' * 10000 + 'MIT' + ')' * 10000]:
            with self.subTest(expression[:20]):
                self.assertFalse(licenses.allowed(expression))


class LicenceCheck(unittest.TestCase):
    """Path dependencies only, so no registry and no network is needed."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def project(self, name, dependency_licence, lock=True):
        root = self.root / name
        for path, package, licence in [(root, 'app', 'license = "MIT"'),
                                       (root / 'dep', 'somecrate', dependency_licence)]:
            (path / 'src').mkdir(parents=True)
            (path / 'src/lib.rs').write_text('', encoding='utf-8')
            manifest = f'[package]\nname = "{package}"\nversion = "1.0.0"\nedition = "2021"\n{licence}\n'
            if path == root:
                manifest += '[dependencies]\nsomecrate = { path = "dep" }\n[workspace]\n'
            (path / 'Cargo.toml').write_text(manifest, encoding='utf-8')
        if lock:
            result = run('cargo', 'generate-lockfile', '--offline', cwd=root)
            self.assertEqual(result.returncode, 0, result.stderr)
        return str(root / 'Cargo.toml')

    def check(self, *manifests):
        options = [item for manifest in manifests for item in ('--manifest-path', manifest)]
        return run(sys.executable, str(CHECKER), '--offline', *options, cwd=self.root)

    def assert_refused(self, licence, shown):
        result = self.check(self.project('refused', licence))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('somecrate 1.0.0', result.stderr)
        self.assertIn(shown, result.stderr)
        self.assertNotIn('app 1.0.0', result.stderr)

    def test_gpl_only_dependency_fails(self):
        self.assert_refused('license = "GPL-3.0-only"', 'GPL-3.0-only')

    def test_dependency_that_also_requires_gpl_fails(self):
        self.assert_refused('license = "MIT AND GPL-3.0-only"', 'MIT AND GPL-3.0-only')

    def test_dependency_without_a_licence_fails(self):
        self.assert_refused('', 'somecrate')

    def test_licence_file_alone_fails(self):
        self.assert_refused('license-file = "src/lib.rs"', 'somecrate')

    def test_choice_of_a_permitted_licence_passes(self):
        result = self.check(self.project('choice', 'license = "GPL-3.0-only OR MIT"'))
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_every_manifest_is_checked(self):
        good = self.project('good', 'license = "MIT"')
        bad = self.project('bad', 'license = "GPL-3.0-only"')
        self.assertEqual(self.check(good, bad).returncode, 1)

    def test_missing_lock_file_cannot_run_and_is_not_created(self):
        manifest = self.project('unlocked', 'license = "MIT"', lock=False)
        result = self.check(manifest)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertFalse((Path(manifest).parent / 'Cargo.lock').exists())

    def test_wrong_option_cannot_run(self):
        self.assertEqual(run(sys.executable, str(CHECKER), '--nope', cwd=self.root).returncode, 2)

    def test_verification_runs_it_in_the_provenance_lane(self):
        script = (ROOT / 'scripts/verify.sh').read_text(encoding='utf-8')
        lane = script[script.index('lane_provenance()'):].split('\n}')[0]
        self.assertIn('scripts/check-provenance.sh', lane)
        self.assertIn('scripts/check-licenses.py', lane)


if __name__ == '__main__':
    unittest.main()
