#!/usr/bin/env python3
"""把已构建好的 ratom 二进制打成 .deb，不依赖 cargo-deb。

为什么不用 cargo-deb：它得在有对应 glibc 的机器上编译安装，而 ubuntu-22.04
的 runner 会捡到缓存里用 2.39 编译的二进制，直接 `GLIBC_2.39 not found`。
这里只做 ar + tar，纯标准库，任何 Linux/macOS 上都能跑。

用法（在仓库根目录）：
    python3 scripts/pack_deb.py <target-triple> [输出目录]

元数据取自 Cargo.toml 的 [package.metadata.deb]。
"""

import io
import json
import pathlib
import subprocess
import sys
import tarfile

ARCH = {"x86_64": "amd64", "aarch64": "arm64"}
# 兜底值，正常情况下取 Cargo.toml 的 depends（与 ubuntu-22.04 基线对齐）
DEPENDS = "libc6 (>= 2.35), libgcc-s1"


def cargo_package() -> dict:
    out = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return json.loads(out)["packages"][0]


def control_file(pkg: dict, arch: str) -> str:
    deb = pkg["metadata"]["deb"]
    desc = pkg["description"]
    extended = deb.get("extended-description") or desc
    body = "\n".join(
        f" {line}" if line else " ." for line in extended.splitlines()
    )
    return (
        f"Package: {pkg['name']}\n"
        f"Version: {pkg['version']}-1\n"
        f"Architecture: {arch}\n"
        f"Maintainer: {deb['maintainer']}\n"
        f"Homepage: {pkg.get('homepage') or pkg.get('repository', '')}\n"
        f"Section: {deb.get('section', 'utility')}\n"
        f"Priority: {deb.get('priority', 'optional')}\n"
        f"Depends: {deb.get('depends') or DEPENDS}\n"
        f"Installed-Size: {deb.get('installed-size', 0)}\n"
        f"Description: {desc}\n"
        f"{body}\n"
    )


def add_entry(tar: tarfile.TarFile, name: str, data: bytes | None, mode: int) -> None:
    info = tarfile.TarInfo(name)
    info.mode = mode
    info.mtime = 0
    info.uid = info.gid = 0
    info.uname = info.gname = "root"
    if data is None:  # 目录条目
        info.type = tarfile.DIRTYPE
        info.size = 0
        tar.addfile(info)
        return
    info.size = len(data)
    tar.addfile(info, io.BytesIO(data))


def with_parent_dirs(names: list[str]) -> list[str]:
    """补齐所有上级目录，按深度升序排在文件之前。

    dpkg 解包时不会为文件自动补建中间目录：缺 ./usr/share/doc/ratom/ 会导致
    "unable to create '.../copyright.dpkg-new': No such file or directory"。
    """
    dirs: list[str] = []
    seen: set[str] = set()
    for name in names:
        parts = pathlib.PurePosixPath(name).parts
        for depth in range(1, len(parts)):
            d = "./" + "/".join(parts[:depth]) + "/"
            if d not in seen:
                seen.add(d)
                dirs.append(d)
    return sorted(dirs, key=lambda p: p.count("/"))


def tar_xz(entries: list[tuple[str, object, int]]) -> bytes:
    """entries: (归档内路径, bytes 或本地文件路径, 权限位)；自动补上级目录条目。"""
    ordered = with_parent_dirs([name for name, _, _ in entries])
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:xz", format=tarfile.GNU_FORMAT) as tar:
        for d in ordered:
            add_entry(tar, d, None, 0o755)
        for name, source, mode in entries:
            data = source if isinstance(source, bytes) else pathlib.Path(source).read_bytes()
            add_entry(tar, name, data, mode)
    return buf.getvalue()


def ar_archive(members: list[tuple[str, bytes]]) -> bytes:
    """写 ar 归档（GNU 风格，成员名以 / 结尾）。"""
    out = io.BytesIO()
    out.write(b"!<arch>\n")
    for name, data in members:
        header_name = (name + "/").encode()
        header = (
            f"{header_name.decode():<16}"
            f"{0:<12}{0:<6}{0:<6}{100644:<8}{len(data):<10}`\n"
        )
        out.write(header.encode())
        out.write(data)
        if len(data) % 2:
            out.write(b"\n")
    return out.getvalue()


def data_entries(assets: list, binary: pathlib.Path) -> list[tuple[str, str, int]]:
    """把 Cargo.toml 的 assets 展开成 (归档内路径, 本地源文件, 权限位)。

    与 cargo-deb 的语义对齐：目标以 "/" 结尾表示目录，包名取其下的源文件名；
    否则目标就是完整文件路径。这样文档装到哪只由 Cargo.toml 一份清单决定。

    首项按约定是二进制，其源路径写的是 cargo 的 target/release/，这里换成
    实际交叉编译产物 target/<triple>/release/ratom。
    """
    entries = []
    for index, (src, dest, mode) in enumerate(assets):
        if index == 0:
            entries.append(("./" + dest.lstrip("./") + binary.name, str(binary), int(str(mode), 8)))
            continue
        source = pathlib.Path(src)
        if not source.is_file():
            sys.exit(f"assets 源文件不存在: {src}")
        target = dest + source.name if dest.endswith("/") else dest
        entries.append(("./" + target.lstrip("./"), src, int(str(mode), 8)))
    return entries


def main() -> None:
    if len(sys.argv) < 2:
        sys.exit("用法: pack_deb.py <target-triple> [输出目录]")
    target = sys.argv[1]
    outdir = pathlib.Path(sys.argv[2] if len(sys.argv) > 2 else "dist")
    pkg = cargo_package()
    arch = ARCH.get(target.split("-")[0])
    if not arch:
        sys.exit(f"未知架构: {target}")

    binary = pathlib.Path(f"target/{target}/release/ratom")
    if not binary.exists():
        sys.exit(f"找不到二进制: {binary}")

    deb_meta = pkg["metadata"]["deb"]
    entries = data_entries(deb_meta["assets"], binary)
    data_tar = tar_xz(entries)

    installed_kb = max(1, (binary.stat().st_size + 1023) // 1024)
    pkg = {**pkg, "metadata": {"deb": {**deb_meta, "installed-size": installed_kb}}}
    ctl = control_file(pkg, arch).encode()
    control_tar = tar_xz([("./control", ctl, 0o644)])

    package = ar_archive(
        [
            ("debian-binary", b"2.0\n"),
            ("control.tar.xz", control_tar),
            ("data.tar.xz", data_tar),
        ]
    )
    outdir.mkdir(parents=True, exist_ok=True)
    out = outdir / f"{pkg['name']}_{pkg['version']}-1_{arch}.deb"
    out.write_bytes(package)
    print(f"{out} ({len(package)} 字节)")


if __name__ == "__main__":
    main()
