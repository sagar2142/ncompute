"""Look up the public packages this repository locks in the open vulnerability database (osv.dev).

    py -3.12 -I scripts\\known_holes.py [REPOSITORY]

Sends names and versions of packages from crates.io and npm, and of the Python packages below;
none of our own. Exit code 1 if one has a known hole. "No longer maintained" is only listed.
"""
import json
import re
import sys
import tomllib
import urllib.request
from pathlib import Path

API = "https://api.osv.dev/v1/"


def locked(repo: Path) -> list[tuple[str, str, str]]:
    found = set()
    for p in tomllib.loads((repo / "Cargo.lock").read_text("utf-8"))["package"]:
        if p.get("source", "").startswith("registry+"):
            found.add(("crates.io", p["name"], p["version"]))
    for path, p in json.loads((repo / "package-lock.json").read_text("utf-8"))["packages"].items():
        if "node_modules/" in path and p.get("resolved", "").startswith("https://registry.npmjs.org/"):
            found.add(("npm", path.split("node_modules/")[-1], p["version"]))
    # What AI jobs get: the group installs these, and PyTorch is in the job images.
    cli = (repo / "python/ncompute-sdk/src/ncompute/cli.py").read_text("utf-8")
    for name, version in re.findall(r'^(?:MODEL|NOTEBOOK)_PACKAGES = "([\w-]+)==([\w.]+)"', cli, re.M):
        found.add(("PyPI", name, version))
    for image in re.findall(r'"ncompute/worker-pytorch:([\d.]+)-', cli):
        found.add(("PyPI", "torch", image))
    return sorted(found)


def ask(path: str, body: object = None) -> dict:
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(API + path, data, {"content-type": "application/json"})
    with urllib.request.urlopen(request, timeout=60) as answer:
        return json.load(answer)


def main() -> int:
    repo = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).parents[1]
    packages, holes = locked(repo), 0
    for start in range(0, len(packages), 500):
        part = packages[start:start + 500]
        queries = [{"package": {"ecosystem": e, "name": n}, "version": v} for e, n, v in part]
        for (_, name, version), result in zip(part, ask("querybatch", {"queries": queries})["results"], strict=True):
            for entry in result.get("vulns", []):
                note = ask("vulns/" + entry["id"])
                if note.get("withdrawn"):
                    continue
                old = any(a.get("database_specific", {}).get("informational") for a in note.get("affected", []))
                holes += not old
                print(f"{'note' if old else 'HOLE'}: {name} {version}: {note.get('summary') or note['id']} ({note['id']})")
    print(f"{len(packages)} public packages, {holes} known holes")
    return 1 if holes else 0


if __name__ == "__main__":
    sys.exit(main())
