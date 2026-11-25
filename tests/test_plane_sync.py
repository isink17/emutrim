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
        self.items = items if items is not None else migrated()
        self.pages = pages
        self.calls = []
        self.writes = []

    def paged(self, path):
        self.calls.append(path)
        if path.endswith("/states/"):
            return [{"id": n.lower(), "name": n} for n in ("Backlog", "Done", "Cancelled")]
        return self.items

    def request(self, method, path, payload=None):
        self.writes.append((method, path, payload))
        for item in self.items:
            if path.endswith(f"/work-items/{item['id']}/"):
                item.update(payload)
                return item
        raise AssertionError(f"unexpected write {method} {path}")


def migrated(state="done"):
    return [{"id": t.plane_id, "sequence_id": t.plane_sequence, "name": t.title, "state": state,
             "description_html": "<p>Manual owner text</p>", "external_source": "selfhosted-plane-et-20261025",
             "external_id": f"legacy-{t.number}"} for t in MODULE.TICKETS]


def issue(state="open", labels=None, title="Title", body="<unsafe>", state_reason=None):
    return {"state": state, "labels": [{"name": x} for x in (labels or [])],
            "title": title, "body": body, "html_url": "https://example.test/i/1", "state_reason": state_reason}


DONE = issue("closed", state_reason="completed")


class SyncTests(unittest.TestCase):
    def plans(self, remote, items=None):
        with patch.object(MODULE, "github_issue", return_value=remote):
            return MODULE.build_plan(FakePlane(items=items))

    def plan(self, remote, items=None):
        return self.plans(remote, items)[0]

    def owned(self, remote):
        items = migrated()
        items[0]["description_html"] = MODULE.OWNERSHIP_MARKER + "old"
        return items

    def test_canonical_plane_cloud_project(self):
        self.assertEqual(MODULE.PROJECT_ID, "fbf8e551-219a-4af8-bfc3-9534ccdbe8f5")
        self.assertEqual(MODULE.DEFAULT_BASE_URL, "https://api.plane.so")
        self.assertEqual([(t.number, t.plane_sequence) for t in MODULE.TICKETS], [(n, n + 7) for n in range(20, 26)])

    def test_open_maps_backlog(self): self.assertEqual(self.plan(issue())["fields"]["state"], "backlog")
    def test_closed_completed_maps_done(self): self.assertEqual(self.plan(DONE)["fields"]["state"], "done")
    def test_closed_not_planned_maps_cancelled(self):
        self.assertEqual(self.plan(issue("closed", state_reason="not_planned"))["fields"]["state"], "cancelled")
    def test_closed_cancel_label_maps_cancelled_without_reason(self):
        self.assertEqual(self.plan(issue("closed", ["duplicate"]))["fields"]["state"], "cancelled")
    def test_closed_unknown_reason_fails_closed(self):
        with self.assertRaises(MODULE.PlaneError): self.plan(issue("closed", state_reason="unknown"))
    def test_completed_conflicting_label_fails_closed(self):
        with self.assertRaises(MODULE.PlaneError): self.plan(issue("closed", ["invalid"], state_reason="completed"))

    def test_migrated_items_map_to_pinned_tickets_without_creating(self):
        plans = self.plans(DONE)
        self.assertEqual([p["plane"] for p in plans], [f"ET-{n}" for n in range(27, 33)])
        self.assertEqual({p["action"] for p in plans}, {"noop"})
        self.assertEqual([p["work_item_id"] for p in plans], [t.plane_id for t in MODULE.TICKETS])

    def test_migrated_state_drift_is_conflict_and_blocks_all_writes(self):
        plane = FakePlane()
        with patch.object(MODULE, "github_issue", return_value=issue()):
            plans = MODULE.build_plan(plane)
            self.assertEqual({p["action"] for p in plans}, {"conflict"})
            with self.assertRaisesRegex(MODULE.PlaneError, "nothing applied"):
                MODULE.apply_plan(plane, plans)
        self.assertEqual(plane.writes, [])

    def test_manual_description_and_name_are_never_planned(self):
        self.assertEqual(self.plan(issue())["fields"], {"state": "backlog"})

    def test_missing_mapped_item_fails_closed_instead_of_creating(self):
        with self.assertRaisesRegex(MODULE.PlaneError, "missing or renumbered"): self.plan(DONE, migrated()[1:])

    def test_renumbered_mapped_item_fails_closed(self):
        items = migrated(); items[0]["sequence_id"] = 99
        with self.assertRaisesRegex(MODULE.PlaneError, "missing or renumbered"): self.plan(DONE, items)

    def test_second_item_claiming_github_identity_is_ambiguous(self):
        items = migrated() + [{"id": "z", "sequence_id": 50, "name": "x", "external_source": "github", "external_id": "isink17/emutrim#20"}]
        with self.assertRaisesRegex(MODULE.PlaneError, "ambiguous"): self.plan(DONE, items)

    def test_duplicate_title_fails_closed(self):
        items = migrated() + [{"id": "z", "sequence_id": 50, "name": MODULE.TICKETS[0].title.upper()}]
        with self.assertRaisesRegex(MODULE.PlaneError, "duplicate work items"): self.plan(DONE, items)

    def test_duplicate_external_identity_fails_closed(self):
        items = migrated() + [{"id": "z", "external_source": "github", "external_id": "x"}, {"id": "y", "external_source": "github", "external_id": "x"}]
        with self.assertRaises(MODULE.PlaneError): self.plan(DONE, items)

    def test_unrelated_items_are_never_touched(self):
        unrelated = {"id": "u", "sequence_id": 13, "name": "Unrelated", "state": "backlog", "external_source": "jira", "external_id": "x"}
        plane = FakePlane(items=self.owned(issue()) + [unrelated])
        with patch.object(MODULE, "github_issue", return_value=DONE):
            MODULE.apply_plan(plane, MODULE.build_plan(plane))
        self.assertTrue(all(unrelated["id"] not in path for _, path, _ in plane.writes))
        self.assertEqual(unrelated["state"], "backlog")

    def test_owned_item_updates_then_repeated_sync_is_noop(self):
        plane = FakePlane(items=self.owned(DONE))
        fresh = lambda n: issue("closed", title=f"Fresh {n}", state_reason="completed")
        with patch.object(MODULE, "github_issue", side_effect=fresh):
            first = MODULE.build_plan(plane)
            self.assertEqual(first[0]["action"], "update")
            self.assertEqual(first[0]["fields"]["name"], "Fresh 20")
            self.assertIn("&lt;unsafe&gt;", first[0]["fields"]["description_html"])
            MODULE.apply_plan(plane, first)
            self.assertEqual(len(plane.writes), 1)
            self.assertNotIn("external_id", plane.writes[0][2])
            self.assertEqual({p["action"] for p in MODULE.build_plan(plane)}, {"noop"})
            MODULE.apply_plan(plane, MODULE.build_plan(plane))
        self.assertEqual(len(plane.writes), 1)

    def test_unknown_action_is_rejected(self):
        with self.assertRaisesRegex(MODULE.PlaneError, "unknown synchronization action"):
            MODULE.apply_plan(FakePlane(), [{"ticket": 20, "plane": "ET-27", "action": "create", "work_item_id": "x", "fields": {}}])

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
    def test_main_default_dry_run_never_mutates(self):
        class NoWritePlane(FakePlane):
            def __init__(self, *_): super().__init__(items=migrated())
            def request(self, *_): raise AssertionError("unexpected API mutation")
        with patch.object(MODULE, "Plane", NoWritePlane), patch.object(MODULE, "github_issue", return_value=issue()), patch.dict("os.environ", {"PLANE_API_KEY": "test-key"}), patch.object(sys, "argv", ["plane_sync.py"]):
            self.assertEqual(MODULE.main(), 0)


if __name__ == "__main__": unittest.main()
