from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/candidate-certification.yml"


class CandidateCertificationWorkflowTests(unittest.TestCase):
    def test_exact_sha_binding_and_global_gates_are_present(self):
        text = WORKFLOW.read_text()
        self.assertIn('test "$(git rev-parse HEAD)" = "$SOURCE_SHA"', text)
        self.assertIn('git merge-base --is-ancestor "$BASE_SHA" "$SOURCE_SHA"', text)
        for workflow in [
            "ci.yml",
            "native-integrations.yml",
            "security.yml",
            "packaging-certification.yml",
            "supply-chain.yml",
            "repository-secret-scan.yml",
            "runtime-tools-portability.yml",
            "mlt-runtime-tools.yml",
            "libreoffice-runtime-v8.yml",
        ]:
            self.assertIn(f"uses: ./.github/workflows/{workflow}", text)

    def test_supply_chain_attestation_permissions_are_available_to_reusable_workflow(self):
        import yaml

        workflow = yaml.safe_load(WORKFLOW.read_text())
        self.assertEqual(workflow["permissions"]["contents"], "read")
        self.assertEqual(workflow["permissions"]["id-token"], "write")
        self.assertEqual(workflow["permissions"]["attestations"], "write")
        self.assertEqual(workflow["permissions"]["artifact-metadata"], "write")
        self.assertEqual(workflow["jobs"]["verify"]["permissions"], {"contents": "read"})
        self.assertEqual(workflow["jobs"]["evidence"]["permissions"], {"contents": "read"})

    def test_scoped_workflows_run_every_job_for_the_candidate(self):
        import yaml

        jobs = yaml.safe_load(WORKFLOW.read_text())["jobs"]
        callers = {}
        for name, job in jobs.items():
            if "uses" not in job:
                continue
            path = ROOT / job["uses"]
            text = path.read_text()
            if "scripts/composition/ci-scope.py" not in text.split("\njobs:", 1)[1]:
                continue
            callers[name] = job.get("with")
            inputs = yaml.safe_load(text)[True]["workflow_call"]["inputs"]
            self.assertEqual(inputs["certify_all"]["type"], "boolean", name)
            self.assertEqual(inputs["candidate_sha"]["type"], "string", name)
        self.assertEqual(set(callers), {"motion", "figma"})
        for name, given in callers.items():
            self.assertEqual(
                given,
                {"certify_all": True, "candidate_sha": "${{ inputs.source_sha }}"},
                name,
            )

    def test_evidence_manifest_is_uploaded(self):
        text = WORKFLOW.read_text()
        self.assertIn("CERTIFICATION.json", text)
        self.assertIn("candidate-certification-${{ inputs.source_sha }}", text)


if __name__ == "__main__":
    unittest.main()
