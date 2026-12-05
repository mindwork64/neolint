import json
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
MATRIX_PATH = ROOT / "compatibility/target-profiles/matrix.json"
EXPECTED_PROFILES = {
    "second-life-mono",
    "second-life-lso",
    "second-life-luau",
    "opensim-xengine",
    "opensim-yengine",
}
EXPECTED_COVERAGE = {
    "standard_api",
    "function_signatures",
    "function_overloads",
    "event_handlers",
    "events",
    "constants",
    "ossl_catalogue",
    "return_type_inference",
    "target_api_version",
    "target_specific_syntax",
    "semantic_checks",
}


class TargetCompatibilityMatrixTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.matrix = json.loads(MATRIX_PATH.read_text(encoding="utf-8"))

    def test_matrix_schema_and_all_supported_profiles_are_present(self):
        self.assertEqual(self.matrix["schema_version"], 1)
        self.assertEqual(len(self.matrix["targets"]), 8)
        self.assertEqual(
            {target["profile"] for target in self.matrix["targets"]},
            EXPECTED_PROFILES,
        )

    def test_catalogue_provenance_matches_the_data_reference(self):
        data_readme = (ROOT / "data/README.md").read_text(encoding="utf-8")
        for target in self.matrix["targets"]:
            self.assertIn(
                target["catalogue_source_revision"],
                data_readme,
                f"unreferenced catalogue revision for {target['profile']}",
            )

    def test_opensim_versions_map_to_the_pinned_catalogues(self):
        snapshots = {
            (target["profile"], target["target_version"]): target[
                "catalogue_snapshot"
            ]
            for target in self.matrix["targets"]
        }
        self.assertEqual(
            snapshots[("opensim-xengine", "0.9.2.2")],
            "xengine-api20",
        )
        self.assertEqual(
            {
                version: snapshots[("opensim-yengine", version)]
                for version in (
                    "0.9.2.2",
                    "0.9.3.0",
                    "0.9.3.1",
                    "master-2026-11-25",
                )
            },
            {
                "0.9.2.2": "yengine-api20",
                "0.9.3.0": "yengine-api22",
                "0.9.3.1": "yengine-api23",
                "master-2026-11-25": "yengine-api24",
            },
        )

    def test_no_live_runtime_is_claimed_as_verified_without_a_run_record(self):
        for target in self.matrix["targets"]:
            self.assertEqual(
                target["live_status"],
                "not_run",
                f"{target['profile']} {target['target_version']} must not "
                "be presented as live-verified without recorded evidence",
            )
            self.assertTrue(target["notes"].strip())
            self.assertRegex(target["catalogue_source_revision"], r"^[0-9a-f]{40}$")

    def test_fixture_manifest_covers_the_required_compatibility_dimensions(self):
        coverage = set()
        case_ids = set()
        for case in self.matrix["cases"]:
            self.assertNotIn(case["id"], case_ids)
            case_ids.add(case["id"])
            coverage.update(case["coverage"])
            fixture = (ROOT / case["path"]).resolve()
            self.assertTrue(
                fixture.is_relative_to(ROOT),
                f"fixture escapes repository root: {case['path']}",
            )
            self.assertTrue(fixture.is_file(), f"missing fixture: {case['path']}")
            self.assertTrue(
                fixture.read_text(encoding="utf-8").strip(),
                f"empty fixture: {case['path']}",
            )

        self.assertEqual(
            EXPECTED_COVERAGE - coverage,
            set(),
            "compatibility fixture corpus is missing coverage categories",
        )

    def test_live_run_template_requires_exact_runtime_and_corpus_metadata(self):
        template = json.loads(
            (ROOT / "compatibility/target-profiles/run-record.template.json")
            .read_text(encoding="utf-8")
        )
        self.assertEqual(template["schema_version"], 1)
        for key in ("runtime", "compiler", "viewer", "environment", "neolint", "corpus"):
            self.assertIn(key, template)
        self.assertIn("version", template["runtime"])
        self.assertIn("version", template["compiler"])
        self.assertIn("catalogue_snapshot", template)
        self.assertIn("catalogue_source_revision", template)
        self.assertIn("manifest_sha256", template["corpus"])
        self.assertIn("fixtures", template["corpus"])
        self.assertIn("overall_status", template)
        self.assertIn("limitations", template)

    def test_static_runner_explicitly_marks_reports_as_non_runtime_evidence(self):
        runner = (ROOT / "scripts/run_target_compatibility.py").read_text(
            encoding="utf-8"
        )
        self.assertIn('"runtime_validation_performed": False', runner)
        self.assertIn('"report_kind": "neolint-static-baseline"', runner)
        self.assertIn('"--engine",\n                "ast"', runner)
        self.assertIn('"analysis_engine": "ast"', runner)
        self.assertIn('"command": command[1:]', runner)
        self.assertIn("No live compiler/runtime checks were performed.", runner)

    def test_jenkins_runs_and_archives_the_static_baseline(self):
        jenkinsfile = (ROOT / "Jenkinsfile").read_text(encoding="utf-8")
        build = "cargo build --locked --bin neolint"
        runner = "scripts/run_target_compatibility.py --binary target/debug/neolint"
        artifact = "target/target-compatibility/neolint-baseline.json"
        self.assertIn(build, jenkinsfile)
        self.assertIn(runner, jenkinsfile)
        self.assertIn(f"archiveArtifacts artifacts: '{artifact}'", jenkinsfile)

    def test_user_docs_distinguish_static_and_live_validation(self):
        compatibility = (ROOT / "docs/target-compatibility.md").read_text(
            encoding="utf-8"
        )
        language = (ROOT / "docs/language-support.md").read_text(
            encoding="utf-8"
        )
        configuration = (ROOT / "docs/configuration.md").read_text(
            encoding="utf-8"
        )
        self.assertIn("A static or baseline pass must never be reported", compatibility)
        self.assertIn("runtime_validation_performed: false", compatibility)
        self.assertIn("[target-compatibility.md](target-compatibility.md)", language)
        self.assertIn("[target-compatibility.md](target-compatibility.md)", configuration)
        self.assertIn("Exact simulator/runtime build", compatibility)
        self.assertIn("OSSL region permissions", compatibility)


if __name__ == "__main__":
    unittest.main()
