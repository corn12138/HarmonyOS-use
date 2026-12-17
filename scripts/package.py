"""Package the native build and dependency notices from the checked-out release tag."""
import argparse
import hashlib
import json
import shutil
import subprocess
import tarfile
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PLATFORMS = {
    "aarch64-apple-darwin": "darwin-arm64",
    "x86_64-apple-darwin": "darwin-x86_64",
    "x86_64-unknown-linux-gnu": "linux-x86_64",
    "x86_64-pc-windows-msvc": "windows-x86_64",
}


def copy_support_files(destination):
    # Local builds can contain device-bound signing files and recordings next to the examples.
    paths = subprocess.check_output([
        "git", "ls-files", "--cached", "-z", "--", "README.md", "LICENSE", "docs", "skills",
        "examples", "tests", "scripts/ai_verify.py",
    ], cwd=ROOT).decode("utf-8").split("\0")
    for name in filter(None, paths):
        path = Path(name)
        source = ROOT / path
        if (not source.is_file() or source.is_symlink() or not source.resolve().is_relative_to(ROOT)
                or path.suffix.lower() in {".hap", ".p12", ".p7b", ".key", ".pem", ".cer", ".csr"}
                or {"build", ".hvigor", "oh_modules", "signing", "__pycache__"}.intersection(path.parts)):
            raise RuntimeError(f"Review unexpected release file {name}")
        output = destination / path
        output.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, output)
    for name in ("LICENSE", "README.md", "scripts/ai_verify.py", "examples/mirror/view.py",
                 "examples/mirror/monitor.py", "examples/mirror/build.sh", "examples/mirror/README.md"):
        if not (destination / name).is_file():
            raise RuntimeError(f"Missing release file {name}")


def notices(destination, metadata):
    destination.mkdir()
    used = {node["id"] for node in metadata["resolve"]["nodes"]}
    index = ["package\tversion\tlicense\tsource"]
    for pkg in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
        if not pkg["source"] or pkg["id"] not in used:
            continue
        src = Path(pkg["manifest_path"]).parent
        files = {f for f in src.rglob("*") if f.is_file() and
                 (f.name.lower().startswith(("licence", "license", "copying", "copyright", "notice", "unlicense"))
                  or "licenses" in [p.lower() for p in f.relative_to(src).parts[:-1]])}
        if pkg["license_file"]:
            files.add(src / pkg["license_file"])
        if not files:
            raise RuntimeError(f"Review the license files for {pkg['name']} {pkg['version']}")
        for file in files:
            output = destination / f"{pkg['name']}-{pkg['version']}" / file.relative_to(src)
            output.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(file, output)
        index.append("\t".join([pkg["name"], pkg["version"], pkg["license"] or "see files",
                                f"https://crates.io/crates/{pkg['name']}/{pkg['version']}"]))
    (destination / "INDEX.tsv").write_text("\n".join(index) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True, choices=PLATFORMS)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    windows = args.target.endswith("windows-msvc")
    stem = "harmonyos-use-" + PLATFORMS[args.target]
    meta = subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--locked",
                                    "--filter-platform", args.target], cwd=ROOT)
    with tempfile.TemporaryDirectory() as d:
        files = Path(d)
        for name in ["hmos", "hm-mcp"]:
            filename = name + (".exe" if windows else "")
            shutil.copy2(args.bin_dir / filename, files / filename)
        copy_support_files(files)
        notices(files / "licenses", json.loads(meta))
        archive = args.out / (stem + (".zip" if windows else ".tar.gz"))
        paths = sorted(p for p in files.rglob("*") if p.is_file())
        if windows:
            with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as bundle:
                for path in paths:
                    bundle.write(path, path.relative_to(files))
        else:
            with tarfile.open(archive, "w:gz") as bundle:
                for path in paths:
                    info = bundle.gettarinfo(str(path), arcname=path.relative_to(files).as_posix())
                    info.uid = info.gid = 0
                    info.uname = info.gname = ""
                    info.mode = 0o755 if path.name in ("hmos", "hm-mcp", "build.sh") else 0o644
                    with path.open("rb") as source:
                        bundle.addfile(info, source)
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        Path(str(archive) + ".sha256").write_text(f"{digest}  {archive.name}\n", encoding="ascii")
        print(archive.name, digest)


if __name__ == "__main__":
    main()
