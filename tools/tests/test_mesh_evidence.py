"""The evidence tool must hash the code of every crate."""
import importlib.util
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location('mesh_evidence', ROOT / 'tools/mesh_asset_evidence.py')
evidence = importlib.util.module_from_spec(spec)
spec.loader.exec_module(evidence)


class CodePaths(unittest.TestCase):
    def test_manifests_and_sources_of_each_crate_are_included(self):
        found = {path.relative_to(ROOT).as_posix() for path in evidence.code_paths(ROOT)}
        self.assertLessEqual({'Cargo.toml', 'Cargo.lock'}, found)
        for crate in (ROOT / 'crates').iterdir():
            with self.subTest(crate.name):
                self.assertIn(f'crates/{crate.name}/Cargo.toml', found)
                self.assertIn(f'crates/{crate.name}/src/lib.rs', found)


if __name__ == '__main__':
    unittest.main()
