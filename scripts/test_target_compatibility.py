import json
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
MATRIX_PATH = ROOT / "compatibility/target-profiles/matrix.json"
SL_TARGETS = {"sl-mono", "sl-lso", "sl-luau"}
OPENSIM_TARGETS = {
    "opensim-xengine-api20",
    "opensim-yengine-api20",
    "opensim-yengine-api22",
    "opensim-yengine-api23",
    "opensim-yengine-api24",
}
ALL_TARGETS = SL_TARGETS | OPENSIM_TARGETS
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
        cls.targets = {target["id"]: target for target in cls.matrix["targets"]}
        cls.cases = {case["id"]: case for case in cls.matrix["cases"]}

    def test_matrix_schema_and_all_supported_target_rows_are_present(self):
        self.assertEqual(self.matrix["schema_version"], 1)
        self.assertEqual(set(self.targets), ALL_TARGETS)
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
                f"unreferenced catalogue revision for {target['id']}",
            )

    def test_opensim_versions_map_to_pinned_engine_catalogues(self):
        expected = {
            "opensim-xengine-api20": ("xengine-api20", "0.9.2.2"),
            "opensim-yengine-api20": ("yengine-api20", "0.9.2.2"),
            "opensim-yengine-api22": ("yengine-api22", "0.9.3.0"),
            "opensim-yengine-api23": ("yengine-api23", "0.9.3.1"),
            "opensim-yengine-api24": ("yengine-api24", "master-2026-11-25"),
        }
        for target_id, (snapshot, version) in expected.items():
            target = self.targets[target_id]
            self.assertEqual(target["catalogue_snapshot"], snapshot)
            self.assertEqual(target["target_version"], version)

    def test_live_status_is_not_verified_without_a_run_record(self):
        for target in self.matrix["targets"]:
            self.assertEqual(target["live_status"], "not_run", target["id"])
            self.assertTrue(target["notes"].strip())
            self.assertRegex(
                target["catalogue_source_revision"], r"^[0-9a-f]{40}$"
            )

    def test_each_case_has_only_relevant_target_rows_and_a_real_fixture(self):
        coverage = set()
        for case in self.matrix["cases"]:
            self.assertTrue(case["target_ids"], case["id"])
            self.assertEqual(len(case["target_ids"]), len(set(case["target_ids"])))
            self.assertTrue(set(case["target_ids"]) <= ALL_TARGETS, case["id"])
            coverage.update(case["coverage"])
            fixture = (ROOT / case["path"]).resolve()
            self.assertTrue(fixture.is_relative_to(ROOT), case["path"])
            self.assertTrue(fixture.is_file(), f"missing fixture: {case['path']}")
            self.assertTrue(fixture.read_text(encoding="utf-8").strip(), case["path"])
        self.assertEqual(EXPECTED_COVERAGE - coverage, set())

    def test_matrix_does_not_run_second_life_or_ossl_probes_on_wrong_platforms(self):
        self.assertEqual(
            sum(len(case["target_ids"]) for case in self.matrix["cases"]),
            40,
        )
        self.assertEqual(
            set(self.cases["standard-lsl-surface"]["target_ids"]),
            ALL_TARGETS,
        )
        self.assertEqual(
            set(self.cases["second-life-print"]["target_ids"]),
            SL_TARGETS,
        )
        verified_state_change_targets = {"sl-mono", "sl-lso"}
        self.assertEqual(
            set(self.cases["second-life-function-state-change"]["target_ids"]),
            verified_state_change_targets,
        )
        self.assertEqual(
            set(self.cases["second-life-function-state-change-if-without-else"]["target_ids"]),
            verified_state_change_targets,
        )
        self.assertEqual(
            set(self.cases["opensim-ossl-overloads"]["target_ids"]),
            OPENSIM_TARGETS,
        )
        for case_id in (
            "opensim-path-update-event",
            "opensim-linkset-data-event",
            "opensim-api-version-constant",
            "opensim-api-version-delta",
        ):
            self.assertEqual(
                set(self.cases[case_id]["target_ids"]),
                OPENSIM_TARGETS,
                case_id,
            )

    def test_second_life_semantic_probes_are_separate(self):
        print_probe = (ROOT / self.cases["second-life-print"]["path"]).read_text(
            encoding="utf-8"
        )
        direct_state_probe = (
            ROOT / self.cases["second-life-function-state-change"]["path"]
        ).read_text(encoding="utf-8")
        conditional_state_probe = (
            ROOT / self.cases["second-life-function-state-change-if-without-else"]["path"]
        ).read_text(encoding="utf-8")
        self.assertIn("print(", print_probe)
        self.assertNotIn("state next", print_probe)
        self.assertIn("state next", direct_state_probe)
        self.assertNotIn("print(", direct_state_probe)
        self.assertIn("advance_state(TRUE);", conditional_state_probe)
        self.assertIn("if (condition) state next;", conditional_state_probe)
        self.assertNotIn("else", conditional_state_probe)
        self.assertNotIn("print(", conditional_state_probe)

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
        self.assertIn("target_id", template)
        self.assertIn("catalogue_snapshot", template)
        self.assertIn("catalogue_source_revision", template)
        self.assertIn("manifest_sha256", template["corpus"])
        self.assertIn("fixtures", template["corpus"])
        self.assertIn("overall_status", template)
        self.assertIn("limitations", template)

    def test_static_runner_filters_by_target_id_and_never_claims_runtime_evidence(self):
        runner = (ROOT / "scripts/run_target_compatibility.py").read_text(
            encoding="utf-8"
        )
        self.assertIn('"runtime_validation_performed": False', runner)
        self.assertIn('"report_kind": "neolint-static-baseline"', runner)
        self.assertIn("validate_matrix(matrix)", runner)
        self.assertIn('for target_id in case["target_ids"]', runner)
        self.assertIn('"target_id": target_id', runner)
        self.assertIn('"--engine",\n                "ast"', runner)
        self.assertIn("No live compiler/runtime checks were performed.", runner)

    def test_jenkins_runs_and_archives_the_static_baseline(self):
        jenkinsfile = (ROOT / "Jenkinsfile").read_text(encoding="utf-8")
        self.assertIn("cargo build --locked --bin neolint", jenkinsfile)
        self.assertIn(
            "scripts/run_target_compatibility.py --binary target/debug/neolint",
            jenkinsfile,
        )
        self.assertIn(
            "archiveArtifacts artifacts: 'target/target-compatibility/neolint-baseline.json'",
            jenkinsfile,
        )

    def test_user_docs_distinguish_static_and_live_validation_and_link_the_runbook(self):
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
        self.assertIn("In-world runbook", compatibility)
        self.assertIn("LSL on Lua", compatibility)
        self.assertIn("DefaultScriptEngine", compatibility)
        self.assertIn("opensimulator.dev/wiki/Threat_level", compatibility)
        self.assertIn("[target-compatibility.md](target-compatibility.md)", language)
        self.assertIn("[target-compatibility.md](target-compatibility.md)", configuration)


if __name__ == "__main__":
    unittest.main()
