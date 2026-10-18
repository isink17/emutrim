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
PROJECT_ID = "01c38088-657a-4efa-af0f-fb95e635b6c4"


@dataclass(frozen=True)
class Ticket:
    number: int
    title: str
    summary: str
    risk: str

    @property
    def external_id(self) -> str:
        return f"isink17/emutrim#{self.number}"

    @property
    def url(self) -> str:
        return ISSUE_URL.format(self.number)

    def description(self, issue: dict) -> str:
        body = issue.get("body") or "(GitHub issue has no description.)"
        return (
            f"<p>GitHub: <a href=\"{escape(issue.get('html_url', self.url), quote=True)}\">{escape(issue.get('html_url', self.url))}</a></p>"
            f"<p>GitHub state: {escape(issue.get('state', 'unknown'))}</p>"
            f"<div>{escape(body).replace(chr(10), '<br>')}</div>"
            f"<p>Validation: {escape(self.summary)}</p>"
            f"<p>Remaining risk: {escape(self.risk)}</p>"
        )


TICKETS = (
    Ticket(20, "ET-22 cleanup failure regression tests", "Focused Windows tests and isolated full Rust suite passed.", "Kernel cleanup failure is represented by deterministic injection."),
    Ticket(21, "ET-22 production Unicode environment and argument integration test", "Production spawn_in_job test verified Unicode environment, quoted argument, Job membership, completion, and zero active processes.", "Windows CI remains the final hosted validation."),
    Ticket(22, "ET-22 repeated synthetic launches and handle accounting", "Eight sequential production launches completed with zero active Job processes and bounded handle accounting.", "Handle-count tolerance accounts for Windows runtime variability."),
    Ticket(23, "ET-22 negative CreateProcess launch test", "Invalid executable returned CreateProcessW failure with zero active Job processes and no fallback launch.", "Kernel-level Job assignment failure is covered by existing production guards."),
    Ticket(24, "ET-22 read-only PR and CI review", "Reviewed exact-head PR and CI carrier; Windows, Linux, and macOS remote checks passed.", "Uncommitted local changes are not covered by remote CI."),
    Ticket(25, "ET-21 read-only acceptance inventory", "Reviewed packaged validation, preflight, and synthetic evidence without enabling runtime acceptance.", "Approved v1.0 baseline and runtime authorization remain outstanding."),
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
    if issue.get("state") == "open":
        return "Backlog"
    if labels & {"not planned", "wontfix", "duplicate", "invalid"}:
        return "Cancelled"
    return "Done"


def build_plan(plane: Plane) -> list[dict]:
    states = plane.paged(f"/api/v1/workspaces/{WORKSPACE}/projects/{PROJECT_ID}/states/")
    state_ids = {name: state_id(states, name) for name in ("Backlog", "Done", "Cancelled")}
    items = plane.paged(
        f"/api/v1/workspaces/{WORKSPACE}/projects/{PROJECT_ID}/work-items/"
    )
    existing = {
        (item.get("external_source"), item.get("external_id")): item
        for item in items
        if item.get("external_source") and item.get("external_id")
    }
    keyed = [item for item in items if item.get("external_source") == EXTERNAL_SOURCE and item.get("external_id")]
    if len(keyed) != len(existing):
        raise PlaneError("duplicate Plane external identity detected")
    plan = []
    for ticket in TICKETS:
        item = existing.get((EXTERNAL_SOURCE, ticket.external_id))
        issue = github_issue(ticket.number)
        if not isinstance(issue, dict) or issue.get("state") not in {"open", "closed"}:
            raise PlaneError(f"GitHub issue #{ticket.number}: invalid state")
        fields = {
            "name": issue.get("title") or ticket.title,
            "description_html": ticket.description(issue),
            "state": state_ids[github_status(issue)],
        }
        if item and item.get("description_html") and "GitHub:" not in item["description_html"]:
            fields.pop("description_html")
        owned_fields = {"name": fields["name"], "state": fields["state"]}
        if "description_html" in fields:
            owned_fields["description_html"] = fields["description_html"]
        if item is None:
            action = "create"
        elif all(item.get(key) == value for key, value in owned_fields.items()):
            action = "noop"
        else:
            action = "update"
        plan.append(
            {
                "ticket": ticket.number,
                "action": action,
                "work_item_id": item.get("id") if item else None,
                "fields": fields,
                "url": ticket.url,
            }
        )
    return plan


def apply_plan(plane: Plane, plan: list[dict]) -> list[dict]:
    applied = []
    for entry in plan:
        if entry["action"] == "noop":
            applied.append({"ticket": entry["ticket"], "action": "noop", "id": entry["work_item_id"]})
            continue
        ticket = next(ticket for ticket in TICKETS if ticket.number == entry["ticket"])
        fields = dict(entry["fields"])
        fields.update({"external_source": EXTERNAL_SOURCE, "external_id": ticket.external_id})
        if entry["action"] == "create":
            fields["project"] = PROJECT_ID
            result = plane.request(
                "POST",
                f"/api/v1/workspaces/{WORKSPACE}/projects/{PROJECT_ID}/work-items/",
                fields,
            )
        else:
            result = plane.request(
                "PATCH",
                f"/api/v1/workspaces/{WORKSPACE}/projects/{PROJECT_ID}/work-items/{entry['work_item_id']}/",
                fields,
            )
        applied.append({"ticket": ticket.number, "action": entry["action"], "id": result.get("id")})
    return applied


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", default=os.environ.get("PLANE_BASE_URL", "http://192.168.1.219"))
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
