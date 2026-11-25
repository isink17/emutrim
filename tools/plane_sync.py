"""Idempotent GitHub issue -> Plane synchronization for EmuTrim.

Dry-run is the default. Authentication is read only from PLANE_API_KEY.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from html import escape
from dataclasses import dataclass
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import Request, urlopen


ISSUE_URL = "https://github.com/isink17/emutrim/issues/{}"
GITHUB_API_URL = "https://api.github.com/repos/isink17/emutrim/issues/{}"
EXTERNAL_SOURCE = "github"
WORKSPACE = "ivan-dev"
PROJECT_ID = "fbf8e551-219a-4af8-bfc3-9534ccdbe8f5"
DEFAULT_BASE_URL = "https://api.plane.so"
OWNERSHIP_MARKER = "<!-- emutrim-plane-sync:v1 -->"


@dataclass(frozen=True)
class Ticket:
    number: int
    title: str
    summary: str
    risk: str
    # Verified Plane Cloud work item (identifier ET-<plane_sequence>) migrated from the
    # self-hosted project on 2026-10-25. Migrated items keep their migration external identity.
    plane_sequence: int
    plane_id: str

    @property
    def external_id(self) -> str:
        return f"isink17/emutrim#{self.number}"

    @property
    def url(self) -> str:
        return ISSUE_URL.format(self.number)

    def description(self, issue: dict) -> str:
        body = issue.get("body") or "(GitHub issue has no description.)"
        return (
            f"{OWNERSHIP_MARKER}<p>GitHub: <a href=\"{escape(issue.get('html_url', self.url), quote=True)}\">{escape(issue.get('html_url', self.url))}</a></p>"
            f"<p>GitHub state: {escape(issue.get('state', 'unknown'))}</p>"
            f"<div>{escape(body).replace(chr(10), '<br>')}</div>"
            f"<p>Validation: {escape(self.summary)}</p>"
            f"<p>Remaining risk: {escape(self.risk)}</p>"
        )


TICKETS = (
    Ticket(20, "ET-22 cleanup failure regression tests", "Focused Windows tests and isolated full Rust suite passed.", "Kernel cleanup failure is represented by deterministic injection.", 27, "0d53c587-b4c5-4038-83de-14b42b92e99b"),
    Ticket(21, "ET-22 production Unicode environment and argument integration test", "Production spawn_in_job test verified Unicode environment, quoted argument, Job membership, completion, and zero active processes.", "Windows CI remains the final hosted validation.", 28, "da02c098-35a1-428d-b949-1144468424e4"),
    Ticket(22, "ET-22 repeated synthetic launches and handle accounting", "Eight sequential production launches completed with zero active Job processes and bounded handle accounting.", "Handle-count tolerance accounts for Windows runtime variability.", 29, "de2639e4-8d12-4823-a2c1-771ceb8a5858"),
    Ticket(23, "ET-22 negative CreateProcess launch test", "Invalid executable returned CreateProcessW failure with zero active Job processes and no fallback launch.", "Kernel-level Job assignment failure is covered by existing production guards.", 30, "4e68873c-6951-46ee-8801-d83ea06d2a1b"),
    Ticket(24, "ET-22 read-only PR and CI review", "Reviewed exact-head PR and CI carrier; Windows, Linux, and macOS remote checks passed.", "Uncommitted local changes are not covered by remote CI.", 31, "ce86f16d-c3a7-4da0-9cec-bcef7c176bb9"),
    Ticket(25, "ET-21 read-only acceptance inventory", "Reviewed packaged validation, preflight, and synthetic evidence without enabling runtime acceptance.", "Approved v1.0 baseline and runtime authorization remain outstanding.", 32, "df2caa31-4e19-473b-a304-7c4667b203bb"),
)


class PlaneError(RuntimeError):
    pass


def github_issue(number: int) -> dict:
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "emutrim-plane-sync",
    }
    if token := os.environ.get("GITHUB_TOKEN"):
        headers["Authorization"] = f"Bearer {token}"
    request = Request(
        GITHUB_API_URL.format(number),
        headers=headers,
    )
    try:
        with urlopen(request, timeout=20) as response:
            value = json.loads(response.read())
            if not isinstance(value, dict):
                raise PlaneError(f"GET GitHub issue #{number}: malformed response")
            return value
    except (HTTPError, URLError, json.JSONDecodeError) as error:
        raise PlaneError(f"GET GitHub issue #{number}: {error}") from error


class Plane:
    def __init__(self, base_url: str, api_key: str):
        self.base_url = base_url.rstrip("/")
        self.headers = {"X-API-Key": api_key, "Accept": "application/json"}

    def request(self, method: str, path: str, payload: dict | None = None) -> dict:
        body = None
        headers = dict(self.headers)
        if payload is not None:
            body = json.dumps(payload).encode("utf-8")
            headers["Content-Type"] = "application/json"
        request = Request(self.base_url + path, data=body, headers=headers, method=method)
        try:
            with urlopen(request, timeout=20) as response:
                raw = response.read()
        except (HTTPError, URLError) as error:
            raise PlaneError(f"{method} {path}: {error}") from error
        if not raw:
            return {}
        try:
            return json.loads(raw)
        except json.JSONDecodeError as error:
            raise PlaneError(f"{method} {path}: non-JSON response") from error

    def paged(self, path: str) -> list[dict]:
        results: list[dict] = []
        cursor: str | None = None
        while True:
            query = {"per_page": "100"}
            if cursor:
                query["cursor"] = cursor
            page = self.request("GET", path + "?" + urlencode(query))
            if not isinstance(page, dict) or not isinstance(page.get("results"), list):
                raise PlaneError(f"GET {path}: malformed pagination response")
            results.extend(page.get("results", []))
            cursor = page.get("next_cursor")
            if not cursor or not page.get("next_page_results"):
                return results


def state_id(states: list[dict], name: str) -> str:
    for state in states:
        if state.get("name") == name:
            return state["id"]
    raise PlaneError(f"Plane state not found: {name}")


def github_status(issue: dict) -> str:
    labels = {str(label.get("name", "")).casefold() for label in issue.get("labels", []) if isinstance(label, dict)}
    state = issue.get("state")
    reason = issue.get("state_reason")
    if state == "open":
        return "Backlog"
    if state != "closed":
        raise PlaneError("GitHub issue has unknown state")
    cancel_labels = labels & {"not planned", "wontfix", "duplicate", "invalid"}
    if reason == "completed":
        if cancel_labels:
            raise PlaneError("GitHub state_reason conflicts with cancellation label")
        return "Done"
    if reason == "not_planned":
        return "Cancelled"
    if cancel_labels:
        return "Cancelled"
    raise PlaneError("closed GitHub issue has missing or unknown state_reason")


def plane_state_value(value: object) -> object:
    return value.get("id") if isinstance(value, dict) else value


def build_plan(plane: Plane) -> list[dict]:
    states = plane.paged(f"/api/v1/workspaces/{WORKSPACE}/projects/{PROJECT_ID}/states/")
    state_ids = {name: state_id(states, name) for name in ("Backlog", "Done", "Cancelled")}
    items = plane.paged(
        f"/api/v1/workspaces/{WORKSPACE}/projects/{PROJECT_ID}/work-items/"
    )
    identities: dict[tuple[str, str], list[dict]] = {}
    for item in items:
        source, external_id = item.get("external_source"), item.get("external_id")
        if source and external_id:
            identities.setdefault((source, external_id), []).append(item)
    collisions = {key: values for key, values in identities.items() if len(values) > 1}
    if collisions:
        detail = "; ".join(f"{key[0]}:{key[1]} ids={[item.get('id') for item in values]}" for key, values in collisions.items())
        raise PlaneError(f"duplicate Plane external identities: {detail}")
    by_id = {item.get("id"): item for item in items}
    plan = []
    for ticket in TICKETS:
        item = by_id.get(ticket.plane_id)
        if item is None or item.get("sequence_id") != ticket.plane_sequence:
            raise PlaneError(f"GitHub issue #{ticket.number}: mapped work item ET-{ticket.plane_sequence} ({ticket.plane_id}) is missing or renumbered")
        other = [i.get("id") for i in identities.get((EXTERNAL_SOURCE, ticket.external_id), []) if i.get("id") != ticket.plane_id]
        if other:
            raise PlaneError(f"GitHub issue #{ticket.number}: ambiguous mapping, also claimed by {other}")
        issue = github_issue(ticket.number)
        if not isinstance(issue, dict) or issue.get("state") not in {"open", "closed"}:
            raise PlaneError(f"GitHub issue #{ticket.number}: invalid state")
        names = {ticket.title.casefold(), str(issue.get("title") or "").casefold()}
        duplicates = [i.get("id") for i in items if i.get("id") != ticket.plane_id and str(i.get("name") or "").casefold() in names]
        if duplicates:
            raise PlaneError(f"GitHub issue #{ticket.number}: duplicate work items {duplicates} share its title")
        desired_state = state_ids[github_status(issue)]
        current_state = plane_state_value(item.get("state"))
        if str(item.get("description_html") or "").startswith(OWNERSHIP_MARKER):
            fields = {
                "name": issue.get("title") or ticket.title,
                "description_html": ticket.description(issue),
                "state": desired_state,
            }
            current = {"name": item.get("name"), "description_html": item.get("description_html"), "state": current_state}
            action = "noop" if current == fields else "update"
        else:
            # Migrated or manually maintained item: only report state drift, never rewrite it.
            fields = {"state": desired_state}
            action = "noop" if current_state == desired_state else "conflict"
        plan.append(
            {
                "ticket": ticket.number,
                "plane": f"ET-{ticket.plane_sequence}",
                "action": action,
                "work_item_id": ticket.plane_id,
                "current_state": current_state,
                "fields": fields,
                "url": ticket.url,
            }
        )
    return plan


def apply_plan(plane: Plane, plan: list[dict]) -> list[dict]:
    unknown = [entry["action"] for entry in plan if entry["action"] not in {"noop", "update", "conflict"}]
    if unknown:
        raise PlaneError(f"unknown synchronization action: {unknown[0]}")
    conflicts = [entry["plane"] for entry in plan if entry["action"] == "conflict"]
    if conflicts:
        raise PlaneError(f"state conflicts need owner review; nothing applied: {', '.join(conflicts)}")
    applied = []
    for entry in plan:
        if entry["action"] == "noop":
            applied.append({"ticket": entry["ticket"], "action": "noop", "id": entry["work_item_id"]})
            continue
        result = plane.request(
            "PATCH",
            f"/api/v1/workspaces/{WORKSPACE}/projects/{PROJECT_ID}/work-items/{entry['work_item_id']}/",
            dict(entry["fields"]),
        )
        applied.append({"ticket": entry["ticket"], "action": "update", "id": result.get("id")})
    return applied


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", default=os.environ.get("PLANE_BASE_URL", DEFAULT_BASE_URL))
    parser.add_argument("--apply", action="store_true", help="write mapped fields; omit for dry-run")
    args = parser.parse_args()
    api_key = os.environ.get("PLANE_API_KEY")
    if not api_key:
        parser.error("PLANE_API_KEY is required; dry-run still performs authenticated reads")
    try:
        plane = Plane(args.base_url, api_key)
        plan = build_plan(plane)
        result = apply_plan(plane, plan) if args.apply else plan
    except PlaneError as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 1
    print(json.dumps({"mode": "apply" if args.apply else "dry-run", "items": result}, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
