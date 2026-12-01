#!/usr/bin/env python3
"""SemVer release & hotfix version helper for harness-sync CI/CD."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

SEMVER_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)$")
BRANCH_RELEASE_RE = re.compile(r"^v?(\d+)\.(\d+)\.0$")
BRANCH_HOTFIX_RE = re.compile(r"^v?(\d+)\.(\d+)\.(\d+)$")
SECTION_RE = re.compile(r"^\s*\[([^\]]+)\]\s*(?:#.*)?$")
VERSION_LINE_RE = re.compile(r'^(\s*version\s*=\s*")([^"]+)(".*)$')
NAME_LINE_RE = re.compile(r'^\s*name\s*=\s*"([^"]+)"\s*(?:#.*)?$')


def parse_semver(version: str) -> tuple[int, int, int]:
    m = SEMVER_RE.match(version.strip())
    if not m:
        raise ValueError(f"invalid strict X.Y.Z version: {version!r}")
    return int(m.group(1)), int(m.group(2)), int(m.group(3))


def format_semver(ver: tuple[int, int, int]) -> str:
    return f"{ver[0]}.{ver[1]}.{ver[2]}"


def parse_cargo_package_version(cargo_toml: Path) -> str:
    text = cargo_toml.read_text(encoding="utf-8")
    in_package = False
    for line in text.splitlines():
        sec = SECTION_RE.match(line)
        if sec:
            in_package = sec.group(1).strip() == "package"
            continue
        if in_package:
            m = VERSION_LINE_RE.match(line)
            if m:
                ver = m.group(2).strip()
                parse_semver(ver)
                return ver
    raise ValueError(f"could not find [package].version in {cargo_toml}")


def update_cargo_toml_version(cargo_toml: Path, new_version: str) -> None:
    parse_semver(new_version)
    lines = cargo_toml.read_text(encoding="utf-8").splitlines(keepends=True)
    out: list[str] = []
    in_package = False
    updated = False

    for line in lines:
        stripped = line.rstrip("\r\n")
        ending = line[len(stripped) :]
        sec = SECTION_RE.match(stripped)
        if sec:
            in_package = sec.group(1).strip() == "package"
            out.append(line)
            continue
        if in_package and not updated:
            m = VERSION_LINE_RE.match(stripped)
            if m:
                out.append(f"{m.group(1)}{new_version}{m.group(3)}{ending}")
                updated = True
                continue
        out.append(line)

    if not updated:
        raise ValueError(f"failed to update [package].version in {cargo_toml}")
    cargo_toml.write_text("".join(out), encoding="utf-8")


def update_cargo_lock_version(
    cargo_lock: Path, new_version: str, package_name: str = "harness-sync"
) -> None:
    parse_semver(new_version)
    lines = cargo_lock.read_text(encoding="utf-8").splitlines(keepends=True)
    out: list[str] = []
    in_pkg_block = False
    is_target_pkg = False
    updated = False

    for line in lines:
        stripped = line.rstrip("\r\n")
        ending = line[len(stripped) :]
        if stripped.strip() == "[[package]]":
            in_pkg_block = True
            is_target_pkg = False
            out.append(line)
            continue
        if SECTION_RE.match(stripped):
            in_pkg_block = False
            is_target_pkg = False
            out.append(line)
            continue
        if in_pkg_block:
            nm = NAME_LINE_RE.match(stripped)
            if nm:
                is_target_pkg = nm.group(1) == package_name
                out.append(line)
                continue
            if is_target_pkg and not updated:
                vm = VERSION_LINE_RE.match(stripped)
                if vm:
                    out.append(f"{vm.group(1)}{new_version}{vm.group(3)}{ending}")
                    updated = True
                    continue
        out.append(line)

    if not updated:
        raise ValueError(
            f"failed to update package {package_name!r} version in {cargo_lock}"
        )
    cargo_lock.write_text("".join(out), encoding="utf-8")


def compute_next_version(
    current: tuple[int, int, int], bump_type: str
) -> tuple[int, int, int]:
    maj, min_v, pat = current
    if bump_type == "release":
        if maj == 0:
            return (1, 0, 0)
        return (maj, min_v + 1, 0)
    if bump_type == "hotfix":
        return (maj, min_v, pat + 1)
    if bump_type == "major":
        return (maj + 1, 0, 0)
    raise ValueError(f"unsupported bump_type: {bump_type!r}")


def list_git_tags(cwd: Path | None = None) -> set[str]:
    proc = subprocess.run(
        ["git", "tag", "-l"],
        cwd=str(cwd) if cwd else None,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return set()
    return {line.strip() for line in proc.stdout.splitlines() if line.strip()}


def parse_existing_tags_arg(raw: str | None) -> set[str]:
    if raw is None or raw.strip() == "" or raw.strip() == "auto":
        return list_git_tags()
    return {item.strip() for item in raw.split(",") if item.strip()}


def resolve_current_version(
    cargo_version: str, existing_tags: set[str] | None
) -> str:
    """Return max(Cargo.toml version, highest stable semver Git tag)."""
    best = parse_semver(cargo_version)
    if existing_tags:
        for tag in existing_tags:
            m = BRANCH_HOTFIX_RE.match(tag.strip())
            if m:
                cand = (int(m.group(1)), int(m.group(2)), int(m.group(3)))
                if cand > best:
                    best = cand
    return format_semver(best)


def detect_release(
    *,
    current_version: str,
    branch: str = "",
    labels: str = "",
    bump: str = "",
    explicit_version: str = "",
    commit_message: str = "",
    existing_tags: set[str] | None = None,
) -> dict[str, object]:
    effective_current = resolve_current_version(current_version, existing_tags)
    current_tuple = parse_semver(effective_current)
    clean_bump = bump.strip().lower()
    clean_branch = branch.strip()
    clean_msg = commit_message.strip()
    clean_explicit = explicit_version.strip().lstrip("vV")
    label_set = {tok.strip().lower() for tok in labels.split(",") if tok.strip()}

    def result(
        *,
        should_release: bool,
        bump_type: str,
        next_version: str,
        reason: str,
    ) -> dict[str, object]:
        tag = f"v{next_version}" if should_release and next_version else ""
        return {
            "should_release": should_release,
            "bump_type": bump_type,
            "current_version": effective_current,
            "next_version": next_version,
            "tag": tag,
            "reason": reason,
        }

    # Prevent infinite loops when release automation pushes `chore(release): ...` commits to main.
    if not clean_bump:
        first_line = clean_msg.splitlines()[0].strip() if clean_msg else ""
        if first_line.startswith("chore(release):") or "[skip release]" in clean_msg:
            return result(
                should_release=False,
                bump_type="none",
                next_version="",
                reason="skipped automated release commit / [skip release] guard",
            )

    chosen_bump = ""
    explicit_branch_ver: tuple[int, int, int] | None = None
    reason = ""

    if clean_bump:
        if clean_bump not in ("release", "hotfix", "major"):
            raise ValueError(
                f"invalid --bump {clean_bump!r}; expected release, hotfix, or major"
            )
        chosen_bump = clean_bump
        reason = f"manual workflow_dispatch bump={chosen_bump}"
    elif clean_branch == "release" or clean_branch.startswith("release/"):
        chosen_bump = "release"
        suffix = clean_branch[len("release/") :] if clean_branch.startswith("release/") else ""
        m = BRANCH_RELEASE_RE.match(suffix)
        if m:
            candidate = (int(m.group(1)), int(m.group(2)), 0)
            if candidate > current_tuple:
                explicit_branch_ver = candidate
        reason = f"branch '{clean_branch}' matched release rule"
    elif clean_branch == "hotfix" or clean_branch.startswith("hotfix/"):
        chosen_bump = "hotfix"
        suffix = clean_branch[len("hotfix/") :] if clean_branch.startswith("hotfix/") else ""
        m = BRANCH_HOTFIX_RE.match(suffix)
        if m:
            candidate = (int(m.group(1)), int(m.group(2)), int(m.group(3)))
            if candidate > current_tuple:
                explicit_branch_ver = candidate
        reason = f"branch '{clean_branch}' matched hotfix rule"
    elif "major" in label_set:
        chosen_bump = "major"
        reason = "PR label 'major' matched"
    elif "release" in label_set:
        chosen_bump = "release"
        reason = "PR label 'release' matched"
    elif "hotfix" in label_set:
        chosen_bump = "hotfix"
        reason = "PR label 'hotfix' matched"
    else:
        return result(
            should_release=False,
            bump_type="none",
            next_version="",
            reason=f"branch '{clean_branch}' and labels {sorted(label_set)} do not trigger a release",
        )

    if clean_explicit:
        explicit_tuple = parse_semver(clean_explicit)
        if explicit_tuple <= current_tuple:
            raise ValueError(
                f"explicit version {clean_explicit} must be strictly greater than current {current_version}"
            )
        next_tuple = explicit_tuple
        reason = f"{reason} (explicit override {clean_explicit})"
    elif explicit_branch_ver is not None:
        next_tuple = explicit_branch_ver
    else:
        next_tuple = compute_next_version(current_tuple, chosen_bump)

    next_ver_str = format_semver(next_tuple)
    tag_name = f"v{next_ver_str}"
    tags = existing_tags if existing_tags is not None else set()
    if tag_name in tags:
        raise ValueError(f"target git tag '{tag_name}' already exists")

    return result(
        should_release=True,
        bump_type=chosen_bump,
        next_version=next_ver_str,
        reason=reason,
    )


def extract_pr_metadata(pulls_json: str, commit_message: str = "") -> tuple[str, str]:
    """Extract (head_branch, labels_csv) from GitHub commit pulls JSON + commit subject fallback."""
    pulls = json.loads(pulls_json or "[]")
    if not isinstance(pulls, list):
        pulls = []
    merged_main = [
        p
        for p in pulls
        if isinstance(p, dict)
        and (p.get("base") or {}).get("ref") == "main"
        and p.get("merged_at")
    ]
    merged_main.sort(key=lambda p: str(p.get("merged_at") or ""), reverse=True)
    chosen = merged_main[0] if merged_main else (pulls[0] if pulls and isinstance(pulls[0], dict) else None)

    branch = ""
    labels: list[str] = []
    if chosen:
        branch = str((chosen.get("head") or {}).get("ref") or "").strip()
        for lbl in chosen.get("labels") or []:
            if isinstance(lbl, dict):
                name = str(lbl.get("name") or "").strip()
                if name:
                    labels.append(name)

    if not branch and commit_message:
        first_line = commit_message.splitlines()[0]
        m = re.match(r"^Merge pull request #\d+ from [^/]+/(\S+)", first_line)
        if m:
            branch = m.group(1)

    return branch, ",".join(labels)


def write_github_output(path: Path, data: dict[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as fh:
        for key in (
            "should_release",
            "bump_type",
            "current_version",
            "next_version",
            "tag",
            "source_branch",
            "reason",
        ):
            if key not in data:
                continue
            val = data[key]
            if isinstance(val, bool):
                sval = "true" if val else "false"
            else:
                sval = str(val).replace("\r", " ").replace("\n", " ")
            fh.write(f"{key}={sval}\n")


def run_self_test() -> None:
    # 1. Version transitions
    assert (
        detect_release(current_version="0.1.0", branch="release/1.0.0")["next_version"]
        == "1.0.0"
    )
    assert (
        detect_release(current_version="0.1.0", branch="release")["next_version"]
        == "1.0.0"
    )
    assert (
        detect_release(current_version="1.0.0", branch="release/1.x")["next_version"]
        == "1.1.0"
    )
    assert (
        detect_release(current_version="1.0.0", branch="release/v1.1.0")[
            "next_version"
        ]
        == "1.1.0"
    )
    assert (
        detect_release(current_version="1.1.0", branch="hotfix/login-crash")[
            "next_version"
        ]
        == "1.1.1"
    )
    assert (
        detect_release(current_version="1.1.1", branch="hotfix")["next_version"]
        == "1.1.2"
    )
    assert (
        detect_release(current_version="1.1.2", branch="release/next")["next_version"]
        == "1.2.0"
    )
    assert (
        detect_release(current_version="1.2.3", bump="major")["next_version"] == "2.0.0"
    )
    assert (
        detect_release(current_version="1.0.0", branch="release/v1.5.0")[
            "next_version"
        ]
        == "1.5.0"
    )
    assert (
        detect_release(current_version="1.1.0", branch="hotfix/1.1.9")["next_version"]
        == "1.1.9"
    )

    # 2. Non-release branches skip unless labeled
    feat_skip = detect_release(current_version="1.1.0", branch="feat/new-ui")
    assert feat_skip["should_release"] is False
    assert feat_skip["bump_type"] == "none"

    label_hotfix = detect_release(
        current_version="1.1.0", branch="feat/urgent-fix", labels="bug, hotfix"
    )
    assert label_hotfix["should_release"] is True
    assert label_hotfix["next_version"] == "1.1.1"
    assert label_hotfix["tag"] == "v1.1.1"

    label_release = detect_release(
        current_version="1.1.1", branch="main-prep", labels="release"
    )
    assert label_release["should_release"] is True
    assert label_release["next_version"] == "1.2.0"

    label_major = detect_release(
        current_version="1.2.0", branch="breaking", labels="major"
    )
    assert label_major["should_release"] is True
    assert label_major["next_version"] == "2.0.0"

    # 3. Release commit loop guard
    loop_skip = detect_release(
        current_version="1.1.0",
        branch="release/1.1.0",
        commit_message="chore(release): v1.1.0",
    )
    assert loop_skip["should_release"] is False

    skip_tag = detect_release(
        current_version="1.1.0",
        branch="hotfix/1.1.1",
        commit_message="fix: urgent [skip release]",
    )
    assert skip_tag["should_release"] is False

    # Manual workflow_dispatch ignores commit message guard and requires explicit > current
    manual = detect_release(
        current_version="1.1.0",
        bump="hotfix",
        commit_message="chore(release): v1.1.0",
    )
    assert manual["should_release"] is True
    assert manual["next_version"] == "1.1.1"

    # 4. Existing tag awareness & invalid explicit version rejection
    auto_advanced = detect_release(
        current_version="1.0.0",
        branch="release/1.1.0",
        existing_tags={"v1.0.0", "v1.1.0"},
    )
    assert auto_advanced["current_version"] == "1.1.0"
    assert auto_advanced["next_version"] == "1.2.0"

    try:
        detect_release(
            current_version="1.0.0",
            bump="release",
            explicit_version="1.1.0",
            existing_tags={"v1.0.0", "v1.1.0"},
        )
        raise AssertionError("expected non-increasing explicit version failure vs existing tag")
    except ValueError as err:
        assert "strictly greater" in str(err)

    try:
        detect_release(
            current_version="1.2.0",
            bump="release",
            explicit_version="1.2.0",
        )
        raise AssertionError("expected non-increasing explicit version failure")
    except ValueError as err:
        assert "strictly greater" in str(err)

    # 5. Apply Cargo.toml + Cargo.lock version updates without touching dependency versions
    with tempfile.TemporaryDirectory() as td:
        tmp = Path(td)
        toml_path = tmp / "Cargo.toml"
        lock_path = tmp / "Cargo.lock"
        toml_path.write_text(
            '[package]\nname = "harness-sync"\nversion = "0.1.0"\nedition = "2021"\n\n'
            '[dependencies]\nserde = { version = "1", features = ["derive"] }\n',
            encoding="utf-8",
        )
        lock_path.write_text(
            "version = 4\n\n"
            '[[package]]\nname = "anyhow"\nversion = "1.0.95"\n\n'
            '[[package]]\nname = "harness-sync"\nversion = "0.1.0"\ndependencies = []\n\n'
            '[[package]]\nname = "clap"\nversion = "4.5.0"\n',
            encoding="utf-8",
        )
        assert parse_cargo_package_version(toml_path) == "0.1.0"
        update_cargo_toml_version(toml_path, "1.1.2")
        update_cargo_lock_version(lock_path, "1.1.2")
        assert parse_cargo_package_version(toml_path) == "1.1.2"
        new_toml = toml_path.read_text(encoding="utf-8")
        new_lock = lock_path.read_text(encoding="utf-8")
        assert 'serde = { version = "1"' in new_toml
        assert 'name = "anyhow"\nversion = "1.0.95"' in new_lock
        assert 'name = "harness-sync"\nversion = "1.1.2"' in new_lock
        assert 'name = "clap"\nversion = "4.5.0"' in new_lock

    # 6. GitHub commit pulls metadata extraction + merge commit subject fallback
    sample_pulls = json.dumps(
        [
            {
                "base": {"ref": "other"},
                "merged_at": "2026-12-01T14:00:00Z",
                "head": {"ref": "feat/old"},
                "labels": [{"name": "hotfix"}],
            },
            {
                "base": {"ref": "main"},
                "merged_at": "2026-12-01T15:00:00Z",
                "head": {"ref": "release/1.0.0"},
                "labels": [{"name": "release"}, {"name": "ci"}],
            },
        ]
    )
    assert extract_pr_metadata(sample_pulls, "feat: merge (#5)") == (
        "release/1.0.0",
        "release,ci",
    )
    assert extract_pr_metadata(
        "[]", "Merge pull request #6 from danhnguyen129/hotfix/fix-sync\n\ndetails"
    ) == ("hotfix/fix-sync", "")

    # 7. Multi-release progression from fixed Cargo.toml=0.1.0 using Git tags baseline
    r1 = detect_release(
        current_version="0.1.0", branch="release/v1.0.0", existing_tags=set()
    )
    assert (r1["current_version"], r1["next_version"], r1["tag"]) == (
        "0.1.0",
        "1.0.0",
        "v1.0.0",
    )
    r2 = detect_release(
        current_version="0.1.0", branch="release/next", existing_tags={"v1.0.0"}
    )
    assert (r2["current_version"], r2["next_version"], r2["tag"]) == (
        "1.0.0",
        "1.1.0",
        "v1.1.0",
    )
    r3 = detect_release(
        current_version="0.1.0",
        branch="hotfix/fix-bug",
        existing_tags={"v1.0.0", "v1.1.0"},
    )
    assert (r3["current_version"], r3["next_version"], r3["tag"]) == (
        "1.1.0",
        "1.1.1",
        "v1.1.1",
    )
    r4 = detect_release(
        current_version="0.1.0",
        branch="hotfix/fix-2",
        existing_tags={"v1.0.0", "v1.1.0", "v1.1.1"},
    )
    assert (r4["current_version"], r4["next_version"], r4["tag"]) == (
        "1.1.1",
        "1.1.2",
        "v1.1.2",
    )
    r5 = detect_release(
        current_version="0.1.0",
        branch="release/next",
        existing_tags={"v1.0.0", "v1.1.0", "v1.1.1", "v1.1.2"},
    )
    assert (r5["current_version"], r5["next_version"], r5["tag"]) == (
        "1.1.2",
        "1.2.0",
        "v1.2.0",
    )

    print("version_bump.py --self-test: all assertions passed!")


def main(argv: list[str] | None = None) -> int:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    if "--self-test" in raw_argv:
        run_self_test()
        return 0

    parser = argparse.ArgumentParser(description="Version detection & apply helper")
    sub = parser.add_subparsers(dest="command", required=True)

    p_detect = sub.add_parser("detect", help="Detect next version from branch/labels/bump")
    p_detect.add_argument("--cargo-toml", default="Cargo.toml")
    p_detect.add_argument("--branch", default="")
    p_detect.add_argument("--labels", default="")
    p_detect.add_argument("--pulls-json-env", default="")
    p_detect.add_argument("--bump", default="")
    p_detect.add_argument("--explicit-version", default="")
    p_detect.add_argument("--commit-message", default="")
    p_detect.add_argument("--existing-tags", default="auto")
    p_detect.add_argument("--github-output", default="")

    p_apply = sub.add_parser("apply", help="Apply version to Cargo.toml and Cargo.lock")
    p_apply.add_argument("--version", required=True)
    p_apply.add_argument("--cargo-toml", default="Cargo.toml")
    p_apply.add_argument("--cargo-lock", default="Cargo.lock")

    args = parser.parse_args(raw_argv)

    try:
        if args.command == "detect":
            cur = parse_cargo_package_version(Path(args.cargo_toml))
            tags = parse_existing_tags_arg(args.existing_tags)
            branch = args.branch
            labels = args.labels
            if args.pulls_json_env and not branch and not labels:
                branch, labels = extract_pr_metadata(
                    os.environ.get(args.pulls_json_env, ""),
                    args.commit_message,
                )
            res = detect_release(
                current_version=cur,
                branch=branch,
                labels=labels,
                bump=args.bump,
                explicit_version=args.explicit_version,
                commit_message=args.commit_message,
                existing_tags=tags,
            )
            res["source_branch"] = (
                f"workflow_dispatch ({args.bump})" if args.bump else branch
            )
            if args.github_output:
                write_github_output(Path(args.github_output), res)
            print(json.dumps(res, indent=2))
            return 0

        if args.command == "apply":
            update_cargo_toml_version(Path(args.cargo_toml), args.version)
            lock = Path(args.cargo_lock)
            if lock.is_file():
                update_cargo_lock_version(lock, args.version)
            print(f"Updated Cargo.toml (and Cargo.lock if present) to {args.version}")
            return 0
    except Exception as exc:  # noqa: BLE001
        print(f"error: {exc}", file=sys.stderr)
        return 1

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
