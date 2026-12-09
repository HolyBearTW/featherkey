"""Featherkey's own copy of the author's model and data release assets.

Every upstream release that is not an app build (the author's app releases are tagged vX.Y.Z) is
copied into one release of this repository, `upstream-models`, as `<tag>--<file>`, beside
`manifest.json` listing them in upstream's order. Files that later leave upstream stay here.
The source history is kept there too as `source-<head>.bundle` (scripts/sync-upstream.ps1 reads it):
a pushed branch would carry upstream's workflow files, which the Actions token may not write. A new
bundle replaces an older one only when it contains that history; after a rewrite both stay.
Readers use it only when the author's repository cannot be read; content is checked by the same
SHA-256 digests GitHub reports upstream, so a mirrored file keeps its upstream identity.

    python scripts/model_catalog/mirror.py sync     (GH_TOKEN with contents: write)
"""
from __future__ import annotations
import hashlib, json, os, re, subprocess, sys, tempfile, time, urllib.error, urllib.parse, urllib.request

REPO = "tavricccc/featherkey"
SOURCE = "Nanako0129/BopoMola"
TAG = "upstream-models"
MANIFEST = "manifest.json"
MANIFEST_URL = f"https://github.com/{REPO}/releases/download/{TAG}/{MANIFEST}"
LIMIT = 2 * 1024**3


def mirrored_name(tag: str, name: str) -> str:
    return f"{tag}--{name}"


def asset_url(tag: str, name: str) -> str:
    return f"https://github.com/{REPO}/releases/download/{TAG}/{mirrored_name(tag, name)}"


def app_release(tag: str) -> bool:
    return re.fullmatch(r"v\d+(\.\d+)*", tag) is not None


def releases(manifest: dict) -> list[dict]:
    """The manifest as GitHub's releases API lists releases, with this mirror's download URLs."""
    if manifest.get("format") != 1 or manifest.get("source") != SOURCE:
        raise ValueError("Unknown mirror manifest")
    return [{"id": r["id"], "tag_name": r["tag_name"], "draft": False, "prerelease": r["prerelease"],
             "assets": [dict(a, browser_download_url=asset_url(r["tag_name"], a["name"])) for a in r["assets"]]}
            for r in manifest["releases"]]


def merge(upstream: list[dict], previous: dict | None, sources: list[dict] | None = None) -> dict:
    """Upstream's current releases first, in its order; releases and files it removed are kept after."""
    rows = [{"id": r["id"], "tag_name": r["tag_name"], "prerelease": r["prerelease"],
             "assets": [{"id": a["id"], "name": a["name"], "size": a["size"], "digest": a["digest"]} for a in r["assets"]]}
            for r in upstream]
    current = {r["tag_name"]: r for r in rows}
    for old in (previous or {}).get("releases", []):
        row = current.get(old["tag_name"])
        if row is None:
            rows.append(old)
            current[old["tag_name"]] = old
            continue
        names = {a["name"] for a in row["assets"]}
        row["assets"] += [a for a in old["assets"] if a["name"] not in names]
    return {"format": 1, "source": SOURCE, "releases": rows,
            "sources": sources if sources is not None else (previous or {}).get("sources", [])}


def request(url: str, method: str = "GET", body: bytes | None = None, headers: dict | None = None):
    headers = {"User-Agent": "Featherkey-Upstream-Mirror/1", "Accept": "application/vnd.github+json",
               "X-GitHub-Api-Version": "2022-11-28", **(headers or {})}
    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if token and urllib.parse.urlsplit(url).hostname in ("api.github.com", "uploads.github.com"):
        headers["Authorization"] = "Bearer " + token
    for attempt in range(4):
        try:
            return urllib.request.urlopen(urllib.request.Request(url, data=body, headers=headers, method=method), timeout=120)
        except urllib.error.HTTPError as error:
            if error.code in (429, 500, 502, 503, 504) and attempt < 3:
                time.sleep(2 ** attempt)
                continue
            raise


def api(path: str, method: str = "GET", value=None):
    body = None if value is None else json.dumps(value).encode()
    with request("https://api.github.com/" + path, method, body, {"Content-Type": "application/json"} if body else None) as response:
        raw = response.read()
        return json.loads(raw) if raw else None


def upstream_releases() -> list[dict]:
    out = []
    for page in range(1, 101):
        rows = api(f"repos/{SOURCE}/releases?per_page=100&page={page}")
        out += [r for r in rows if not r["draft"] and not app_release(r["tag_name"])]
        if len(rows) < 100:
            return out
    raise ValueError("Release pagination exceeded bound; refusing a partial mirror")


def own_release() -> dict:
    try:
        return api(f"repos/{REPO}/releases/tags/{TAG}")
    except urllib.error.HTTPError as error:
        if error.code != 404:
            raise
    return api(f"repos/{REPO}/releases", "POST", {
        "tag_name": TAG, "target_commitish": "main", "name": "上游模型鏡像", "make_latest": "false",
        "body": f"由 upstream-mirror workflow 自動維護：{SOURCE} 的模型與資料附件（`<tag>--<檔名>`）及 `{MANIFEST}`。"
                "只在原作者倉庫無法讀取時使用；請勿手動修改。"})


def own_assets(release: dict) -> dict[str, dict]:
    out = {}
    for page in range(1, 21):
        rows = api(f"repos/{REPO}/releases/{release['id']}/assets?per_page=100&page={page}")
        out.update({a["name"]: a for a in rows})
        if len(rows) < 100:
            return out
    raise ValueError("Asset pagination exceeded bound")


def upload(release: dict, name: str, path: str) -> dict:
    url = f"https://uploads.github.com/repos/{REPO}/releases/{release['id']}/assets?name={urllib.parse.quote(name)}"
    with open(path, "rb") as stream:
        data = stream.read()  # Bytes, not a stream, so a retried request resends the whole file.
    with request(url, "POST", data, {"Content-Type": "application/octet-stream"}) as response:
        return json.load(response)


def copy(release: dict, tag: str, asset: dict) -> None:
    digest = asset.get("digest") or ""
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest) or not 0 < asset["size"] <= LIMIT:
        raise ValueError(f"{tag}/{asset['name']}: upstream gives no usable SHA-256 or size")
    with tempfile.TemporaryDirectory() as folder:
        path = os.path.join(folder, "asset")
        hasher = hashlib.sha256()
        with request(asset["browser_download_url"]) as response, open(path, "wb") as output:
            while block := response.read(1024 * 1024):
                hasher.update(block)
                output.write(block)
        if os.path.getsize(path) != asset["size"] or "sha256:" + hasher.hexdigest() != digest:
            raise ValueError(f"{tag}/{asset['name']}: download does not match upstream's size and SHA-256")
        uploaded = upload(release, mirrored_name(tag, asset["name"]), path)
    if uploaded["size"] != asset["size"] or uploaded.get("digest") not in (None, digest):
        raise ValueError(f"{tag}/{asset['name']}: uploaded copy differs")
    print(f"Mirrored {tag}/{asset['name']} ({asset['size']} bytes)")


def filehash(path: str) -> str:
    with open(path, "rb") as stream:
        return "sha256:" + hashlib.file_digest(stream, "sha256").hexdigest()


def sync_source(release: dict, assets: dict[str, dict], previous: list[dict]) -> tuple[list[dict], list[int]]:
    """The source bundles to keep, newest first, uploading one for upstream's current history if needed,
    and the superseded bundles to delete once the manifest no longer lists them."""
    with tempfile.TemporaryDirectory() as folder:
        git = os.path.join(folder, "source.git")
        subprocess.run(["git", "clone", "--quiet", "--mirror", f"https://github.com/{SOURCE}.git", git], check=True)
        head = subprocess.check_output(["git", "-C", git, "rev-parse", "HEAD"], text=True).strip()
        if any(s["head"] == head for s in previous):
            return previous, []
        name = f"source-{head[:12]}.bundle"
        path = os.path.join(folder, name)
        subprocess.run(["git", "-C", git, "bundle", "create", "--quiet", path, "--all"], check=True)
        subprocess.run(["git", "bundle", "verify", "--quiet", path], cwd=git, check=True)
        uploaded = upload(release, name, path)
        entry = {"name": name, "head": head, "size": uploaded["size"], "digest": filehash(path)}
        kept, retired = [], []
        for old in previous:
            contained = subprocess.run(["git", "-C", git, "merge-base", "--is-ancestor", old["head"], head], capture_output=True).returncode == 0
            if not contained:
                kept.append(old)
            elif old["name"] in assets:
                retired.append(assets[old["name"]]["id"])
    print(f"Source bundle {name} for {head}")
    return [entry] + kept, retired


def publish_manifest(release: dict, assets: dict[str, dict], manifest: dict) -> None:
    data = (json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode()
    if MANIFEST in assets:
        with request(assets[MANIFEST]["browser_download_url"]) as response:
            if response.read() == data:
                print("Manifest unchanged")
                return
    with tempfile.TemporaryDirectory() as folder:
        path = os.path.join(folder, MANIFEST)
        with open(path, "wb") as output:
            output.write(data)
        staged = upload(release, MANIFEST + ".new", path)
    # Readers see the old manifest until the new one is complete under its final name.
    if MANIFEST in assets:
        api(f"repos/{REPO}/releases/assets/{assets[MANIFEST]['id']}", "DELETE")
    api(f"repos/{REPO}/releases/assets/{staged['id']}", "PATCH", {"name": MANIFEST})
    print("Manifest published")


def sync() -> None:
    upstream = upstream_releases()
    release = own_release()
    assets = own_assets(release)
    for name in [n for n in assets if n == MANIFEST + ".new"]:
        api(f"repos/{REPO}/releases/assets/{assets.pop(name)['id']}", "DELETE")
    previous = None
    if MANIFEST in assets:
        with request(assets[MANIFEST]["browser_download_url"]) as response:
            previous = json.load(response)
    for r in upstream:
        for a in r["assets"]:
            have = assets.get(mirrored_name(r["tag_name"], a["name"]))
            if have is None:
                copy(release, r["tag_name"], a)
            elif have["size"] != a["size"] or have.get("digest") != a.get("digest"):
                raise ValueError(f"{r['tag_name']}/{a['name']} changed upstream under the same name; review before replacing the mirror copy")
    sources, retired = sync_source(release, assets, (previous or {}).get("sources", []))
    publish_manifest(release, own_assets(release), merge(upstream, previous, sources))
    for asset in retired:
        api(f"repos/{REPO}/releases/assets/{asset}", "DELETE")


if __name__ == "__main__":
    if sys.argv[1:] != ["sync"]:
        sys.exit(__doc__)
    sync()
