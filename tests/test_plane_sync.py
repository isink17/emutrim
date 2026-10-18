import importlib.util
import json
import sys
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location("plane_sync", "tools/plane_sync.py")
MODULE = importlib.util.module_from_spec(SPEC)
sys.modules["plane_sync"] = MODULE
SPEC.loader.exec_module(MODULE)


class Response:
    def __init__(self, value): self.value = value
    def __enter__(self): return self
    def __exit__(self, *_): return None
    def read(self): return json.dumps(self.value).encode()


class FakePlane:
    def __init__(self, items=None, pages=None):
        self.items = items or []
        self.pages = pages
        self.calls = []

    def paged(self, path):
        self.calls.append(path)
        if path.endswith("/states/"):
            return [{"id": n.lower(), "name": n} for n in ("Backlog", "Done", "Cancelled")]
        return self.items


def issue(state="open", labels=None, title="Title", body="<unsafe>"):
    return {"state": state, "labels": [{"name": x} for x in (labels or [])],
            "title": title, "body": body, "html_url": "https://example.test/i/1"}


class SyncTests(unittest.TestCase):
    def plan(self, remote, items=None):
        with patch.object(MODULE, "github_issue", return_value=remote):
            return MODULE.build_plan(FakePlane(items=items))[0]

    def test_open_maps_backlog(self): self.assertEqual(self.plan(issue())["fields"]["state"], "backlog")
    def test_closed_completed_maps_done(self): self.assertEqual(self.plan(issue("closed"))["fields"]["state"], "done")
    def test_closed_not_planned_maps_cancelled(self):
        self.assertEqual(self.plan(issue("closed", ["not planned"]))["fields"]["state"], "cancelled")
    def test_existing_item_is_updated_not_created(self):
        item = {"id": "x", "external_source": "github", "external_id": "isink17/emutrim#20", "description_html": "GitHub: old"}
        self.assertEqual(self.plan(issue(), [item])["action"], "update")
    def test_missing_item_is_created(self): self.assertEqual(self.plan(issue())["action"], "create")
    def test_duplicate_matching_key_does_not_create(self):
        items = [{"id": "x", "external_source": "github", "external_id": "isink17/emutrim#20"}, {"id": "y", "external_source": "github", "external_id": "isink17/emutrim#20"}]
        with self.assertRaises(MODULE.PlaneError): self.plan(issue(), items)
    def test_unchanged_item_is_noop(self):
        remote = issue()
        expected = self.plan(remote)
        item = {"id": "x", "external_source": "github", "external_id": "isink17/emutrim#20",
                "name": expected["fields"]["name"], "state": expected["fields"]["state"],
                "description_html": expected["fields"]["description_html"]}
        self.assertEqual(self.plan(remote, [item])["action"], "noop")
    def test_manual_description_is_preserved(self):
        item = {"id": "x", "external_source": "github", "external_id": "isink17/emutrim#20", "description_html": "Manual owner text"}
        self.assertNotIn("description_html", self.plan(issue(), [item])["fields"])
    def test_html_is_escaped(self): self.assertIn("&lt;unsafe&gt;", self.plan(issue())["fields"]["description_html"])
    def test_title_refreshes(self): self.assertEqual(self.plan(issue(title="Fresh"))["fields"]["name"], "Fresh")
    def test_invalid_state_fails_closed(self):
        with self.assertRaises(MODULE.PlaneError): self.plan({"state": "unknown"})
    def test_github_failure_is_wrapped(self):
        from urllib.error import URLError
        with patch.object(MODULE, "urlopen", side_effect=URLError("offline")):
            with self.assertRaises(MODULE.PlaneError): MODULE.github_issue(20)
    def test_malformed_github_payload_fails_closed(self):
        with patch.object(MODULE, "urlopen", return_value=Response([])):
            with self.assertRaises(MODULE.PlaneError): MODULE.github_issue(20)
    def test_malformed_plane_page_fails_closed(self):
        class P(MODULE.Plane):
            def request(self, *_): return {"unexpected": []}
        with self.assertRaisesRegex(MODULE.PlaneError, "malformed"): P("http://x", "secret").paged("/x")
    def test_plane_failure_is_not_retried(self):
        class P(MODULE.Plane):
            def request(self, *_): raise MODULE.PlaneError("401")
        with self.assertRaisesRegex(MODULE.PlaneError, "401"): P("http://x", "secret").paged("/x")
    def test_pagination_follows_cursor(self):
        class P(MODULE.Plane):
            def __init__(self): self.n = 0
            def request(self, *_):
                self.n += 1
                return {"results": [{"id": self.n}], "next_cursor": "x" if self.n == 1 else None, "next_page_results": self.n == 1}
        p = P(); self.assertEqual(len(p.paged("/x")), 2)
    def test_default_is_dry_run(self):
        with open("tools/plane_sync.py", encoding="utf-8") as source:
            self.assertIn("--apply", source.read())


if __name__ == "__main__": unittest.main()
