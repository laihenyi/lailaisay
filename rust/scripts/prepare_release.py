#!/usr/bin/env python3
"""Prepare all three lailaisay channels. Only 'notarize' submits a binary."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
REPO = "laihenyi/lailaisay"
PKG = "lailaisay.pkg"
DIRECT = "lailaisay-notarized.zip"
PORTABLE = "lailaisay-windows.zip"
APP = "lailaisay.app"
BUNDLED_WHISPER = "ggml-small-q5_1.bin"
BUNDLED_WHISPER_SHA256 = "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb"
WINDOWS_FILES = {
    "lailaisay-app.exe", "lailaisay-whisper-cpu.exe", "lailaisay-whisper-avx2.exe",
    "lailaisay-cohere-cpu.exe", "lailaisay-cohere-avx2.exe", "lailaisay-cohere-vulkan.exe",
    BUNDLED_WHISPER, "WHISPER-LICENSE.txt",
    "msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll", "THIRD-PARTY-NOTICES.txt",
    "lailaisay-whisper-vulkan.exe", "lailaisay-diagnostics.cmd", "LICENSE",
    "FONT-LICENSE.txt", "README.txt", "build-info.json",
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def run(*args, capture=False, dist=None):
    env = os.environ.copy()
    if dist:
        for key in ("TOK_APP_BIN", "TOK_CARGO_TARGET", "TOK_FEATURES", "CARGO_TARGET_DIR"):
            env.pop(key, None)
        env.update(LAILAISAY_DIST_DIR=str(dist), FASTLANE_SKIP_UPDATE_CHECK="1", FASTLANE_OPT_OUT="1")
    return subprocess.run(args, cwd=ROOT, check=True, env=env, text=True,
                          stdout=subprocess.PIPE if capture else None).stdout


def source_version():
    info = plistlib.loads((ROOT / "macos/Info.plist").read_bytes())
    version, build = info["CFBundleShortVersionString"], info["CFBundleVersion"]
    require(re.fullmatch(r"\d+\.\d+\.\d+", version) and build.isdecimal(), "Invalid version/build")
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]
    require(workspace["package"]["version"] == version, "Cargo.toml and Info.plist disagree")
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
    locked = {(p["name"], p["version"]) for p in packages if p["name"].startswith("lailaisay-")}
    require(locked == {(Path(m).name, version) for m in workspace["members"]}, "Stale Cargo.lock")
    metadata = ROOT / "fastlane/metadata"
    for locale in ("zh-Hant", "en-US"):
        require(version in (metadata / locale / "release_notes.txt").read_text(), f"Stale {locale} notes")
    review = (metadata / "review_information/notes.txt").read_text()
    require(f"{version} (build {build})" in review, "Stale App Review notes")
    notes = (ROOT / f"release-notes/{version}.md").read_text()
    for name in (DIRECT, PORTABLE, f"lailaisay-Setup-{version}.<run>-x64.exe"):
        require(name in notes, f"Release notes missing {name}")
    return version, build


def clean_commit():
    require(not run("git", "status", "--porcelain", capture=True).strip(), "Commit changes before packaging")
    return run("git", "rev-parse", "HEAD", capture=True).strip()


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def checksum(path, create=False):
    require(path.is_file() and not path.is_symlink(), f"Missing or linked asset: {path}")
    digest = sha(path)
    sidecar = path.with_name(path.name + ".sha256")
    # Text-mode reads normalize CRLF and hide a filename error in macOS shasum -c.
    line = f"{digest}  {path.name}\n".encode("ascii")
    if create:
        sidecar.write_bytes(line)
    require(not sidecar.is_symlink() and sidecar.read_bytes() == line,
            f"Checksum mismatch: {path.name}")
    return digest


def check_ci(ci, commit):
    require(ci["workflowName"] == "rust" and ci["event"] in ("push", "workflow_dispatch")
            and ci["headSha"] == commit and ci["status"] == "completed"
            and ci["conclusion"] == "success", "Expected a green rust run at this commit")
    passed = {j["name"] for j in ci["jobs"] if j["conclusion"] == "success"}
    require({"test", "macos", "windows"} <= passed, "Full Linux, macOS and Windows CI required")
    require(isinstance(ci["number"], int) and 0 < ci["number"] <= 65535, "Invalid Windows build")
    return ci["number"]


def check_windows(folder, win_version, commit):
    setup = f"lailaisay-Setup-{win_version}-x64.exe"
    hashes = {name: checksum(folder / name) for name in (setup, PORTABLE)}
    with (folder / setup).open("rb") as exe:
        require(exe.read(2) == b"MZ", "Invalid Windows setup")
    with zipfile.ZipFile(folder / PORTABLE) as archive:
        names = archive.namelist()
        require(len(names) == len(set(names)) and all(
            n.startswith("lailaisay/") and ".." not in n.split("/") and "\\" not in n for n in names),
            "Invalid portable archive paths")
        require(not any(n.lower().endswith(".gguf") for n in names), "Cohere weights must be downloaded separately")
        require(archive.testzip() is None, "Portable archive failed CRC")
        for name in WINDOWS_FILES:
            path = "lailaisay/" + name
            require(path in names and archive.getinfo(path).file_size, f"Missing Windows file: {name}")
            if name.endswith((".exe", ".dll")):
                with archive.open(path) as exe:
                    require(exe.read(2) == b"MZ", f"Invalid Windows executable: {name}")
        with archive.open("lailaisay/" + BUNDLED_WHISPER) as model:
            require(hashlib.file_digest(model, "sha256").hexdigest() == BUNDLED_WHISPER_SHA256,
                    "Incorrect bundled Whisper model")
        license_text = archive.read("lailaisay/WHISPER-LICENSE.txt").decode("utf-8").splitlines()
        require(license_text == (ROOT / "windows/WHISPER-LICENSE.txt").read_text(encoding="utf-8").splitlines(),
                "Incorrect bundled Whisper license")
        info = json.loads(archive.read("lailaisay/build-info.json"))
        require(info["version"] == win_version and info["commit"] == commit,
                "Portable archive version/commit mismatch")
        require(isinstance(info.get("runtimeSourceVersion"), str) and info["runtimeSourceVersion"].strip(),
                "Missing portable Visual C++ runtime version")
    return hashes


def parts(v):
    return tuple(map(int, v.split("."))) + (0,) * (2 - v.count("."))


def check_app(app, store):
    contents = app / "Contents"
    info = plistlib.loads((contents / "Info.plist").read_bytes())
    require(info == plistlib.loads((ROOT / "macos/Info.plist").read_bytes())
            and info["CFBundleIdentifier"] == "com.yikai.lailaisay", "Unexpected Mac Info.plist")
    require((contents / "embedded.provisionprofile").is_file() == store, "Wrong provisioning profile")
    run("codesign", "--verify", "--deep", "--strict", app)
    identity = subprocess.check_output(["codesign", "-dv", "--verbose=4", app],
                                       stderr=subprocess.STDOUT, text=True)
    authority = "3rd Party Mac Developer Application" if store else "Developer ID Application"
    require(f"Authority={authority}:" in identity and "TeamIdentifier=S6EDV86VSB" in identity,
            "Unexpected signing authority")
    entitlement = "lailaisay-appstore.entitlements" if store else "lailaisay.entitlements"
    signed = subprocess.check_output(["codesign", "-d", "--entitlements", "-", "--xml", app],
                                     stderr=subprocess.DEVNULL)
    require(plistlib.loads(signed) == plistlib.loads((ROOT / "macos" / entitlement).read_bytes()),
            "Unexpected signed entitlements")
    libs = [lib for lib in (contents / "Frameworks").glob("lib*.dylib") if not lib.is_symlink()]
    require(any(lib.name.startswith("libtranscribe.") for lib in libs), "Missing transcribe.cpp")
    for binary in [contents / "MacOS/lailaisay-app", *libs]:
        require(set(run("lipo", "-archs", binary, capture=True).split()) == {"arm64", "x86_64"},
                f"Not universal: {binary}")
        for arch in ("arm64", "x86_64"):
            output = run("vtool", "-arch", arch, "-show-build", binary, capture=True)
            minimum = re.search(r"\bminos\s+([\d.]+)", output)
            require(minimum and parts(minimum[1]) <= parts(info["LSMinimumSystemVersion"]),
                    f"Unsupported macOS minimum: {arch} {binary.name}")


def check_macs(pkg, direct):
    signature = run("pkgutil", "--check-signature", pkg, capture=True)
    require("3rd Party Mac Developer Installer:" in signature and "(S6EDV86VSB)" in signature,
            "Wrong installer signature")
    with tempfile.TemporaryDirectory() as temp:
        dest = Path(temp)
        run("pkgutil", "--expand-full", pkg, dest / "store")
        apps = list((dest / "store").rglob(APP))
        require(len(apps) == 1, "Expected one App Store app")
        check_app(apps[0], True)
        with zipfile.ZipFile(direct) as archive:
            require(all(n.startswith(APP + "/") and ".." not in n.split("/")
                        and "/._" not in n and "__MACOSX" not in n for n in archive.namelist()),
                    "Invalid Mac zip or AppleDouble entries")
        run("unzip", "-q", direct, "-d", dest)
        check_app(dest / APP, False)
        run("xcrun", "stapler", "validate", dest / APP)
        run("spctl", "--assess", "--type", "execute", "-vv", dest / APP)


def notes_for(version, number):
    return (ROOT / f"release-notes/{version}.md").read_text().replace("<run>", str(number))


def verify(folder, version, build, commit, ci):
    number = check_ci(ci, commit)
    win_version = f"{version}.{number}"
    store, windows, github = (folder / name for name in ("app-store", "windows", "github"))
    pkg_hash = checksum(store / PKG)
    win_hashes = check_windows(windows, win_version, commit)
    for directory, binaries in [(store, [PKG]), (windows, win_hashes), (github, [*win_hashes, DIRECT])]:
        expected = {file for name in binaries for file in (name, name + ".sha256")}
        require(not directory.is_symlink() and {p.name for p in directory.iterdir()} == expected,
                f"Missing or unexpected release file in {directory}")
    for name, digest in win_hashes.items():
        require(checksum(github / name) == digest, f"Different Windows assets: {name}")
    direct_hash = checksum(github / DIRECT)
    require((folder / "release-notes.md").read_text() == notes_for(version, number), "Stale release notes")
    check_macs(store / PKG, github / DIRECT)
    return {"version": version, "mac_build": build, "windows_version": win_version, "commit": commit,
            "ci": ci, "sha256": {PKG: pkg_hash, DIRECT: direct_hash, **win_hashes}}


def build_macs(work, commit):
    require(not work.exists(), f"Existing Mac build: {work}. Keep it or move it aside before rebuilding.")
    work.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=work.parent) as tmp:
        stage = Path(tmp)
        store, direct = stage / "app-store", stage / "direct"
        run("./scripts/package-macos-app.sh", "--universal", "--app-store", dist=store)
        run("sh", "scripts/check_fastlane_tests.sh", dist=store)
        run("fastlane", "mac", "verify_package", dist=store)
        check_app(store / APP, True)
        checksum(store / PKG, create=True)
        run("./scripts/package-macos-app.sh", "--universal", "--developer-id", dist=direct)
        check_app(direct / APP, False)
        require(clean_commit() == commit, "Sources changed while building")
        stage.rename(work)


def assemble(work, dest, version, build, commit, run_id):
    require(not dest.exists(), f"Existing release: {dest}. Use verify or move it aside first.")
    fields = "databaseId,workflowName,headSha,headBranch,number,status,conclusion,event,jobs,url"
    ci = json.loads(run("gh", "run", "view", str(run_id), "-R", REPO, "--json", fields, capture=True))
    require(ci["databaseId"] == run_id, "Unexpected Actions run")
    number = check_ci(ci, commit)
    ci["jobs"] = [{k: j[k] for k in ("name", "conclusion")} for j in ci["jobs"]]
    checksum(work / "app-store" / PKG)
    checksum(work / "direct" / DIRECT)
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
        stage = Path(tmp)
        store, windows, github = (stage / name for name in ("app-store", "windows", "github"))
        for directory in (store, windows, github):
            directory.mkdir()
        for prefix in ("lailaisay-Windows-x64", "lailaisay-Windows-Installer-x64"):
            run("gh", "run", "download", str(run_id), "-R", REPO, "-n", f"{prefix}-{commit}", "-D", windows)
        binaries = check_windows(windows, f"{version}.{number}", commit)
        for suffix in ("", ".sha256"):
            shutil.copyfile(work / "app-store" / (PKG + suffix), store / (PKG + suffix))
            shutil.copyfile(work / "direct" / (DIRECT + suffix), github / (DIRECT + suffix))
            for name in binaries:
                shutil.copyfile(windows / (name + suffix), github / (name + suffix))
        (stage / "release-notes.md").write_text(notes_for(version, number))
        manifest = verify(stage, version, build, commit, ci)
        (stage / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
        require(clean_commit() == commit, "Sources changed while assembling")
        stage.rename(dest)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("check", help="Check source versions and notes without building")
    commands.add_parser("mac", help="Build and sign both universal Mac packages locally")
    commands.add_parser("notarize", help="Submit only the Developer ID app to Apple and staple the ticket")
    commands.add_parser("assemble", help="Import Windows CI assets and verify all three channels").add_argument(
        "--run", type=int, required=True, help="GitHub Actions run ID")
    commands.add_parser("verify", help="Recheck the complete local release against the current checkout")
    args = parser.parse_args()
    version, build = source_version()
    print(f"lailaisay {version} ({build})", flush=True)
    if args.command == "check":
        return
    commit = clean_commit()
    work = ROOT / "dist/release-builds" / commit
    dest = ROOT / "dist/releases" / f"{version}-{build}"
    if args.command == "mac":
        build_macs(work, commit)
        print(f"Mac builds: {work}")
    elif args.command == "notarize":
        direct = work / "direct"
        require(not (direct / DIRECT).exists(), "Already packaged. Verify the existing notarization first.")
        checksum(work / "app-store" / PKG)
        check_app(direct / APP, False)
        run("./scripts/notarize-macos.sh", dist=direct)
        checksum(direct / DIRECT, create=True)
        print(f"Notarized: {direct / DIRECT}")
    else:
        if args.command == "assemble":
            assemble(work, dest, version, build, commit, args.run)
        else:
            manifest = json.loads((dest / "manifest.json").read_text())
            require(manifest == verify(dest, version, build, commit, manifest["ci"]), "Manifest mismatch")
        print(f"Verified App Store, Windows and GitHub: {dest}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, KeyError, ValueError, subprocess.CalledProcessError, zipfile.BadZipFile) as error:
        raise SystemExit(f"Release check failed: {error}") from None
