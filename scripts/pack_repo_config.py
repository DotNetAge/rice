#!/usr/bin/env python3
"""把 APT 源配置打成一个小 deb：公钥 + sources.list.d 条目。

用户装一次 `apt install ./ratom-archive.deb`，之后 `apt install ratom`、
`apt upgrade` 就是普通的 apt 命令，不用再碰 curl 与 dearmor。

用 Chrome/Docker/微软那套做法：源注册与包本体分开，源配置自己也是一个包。

用法（仓库根）：
    python3 scripts/pack_repo_config.py [输出目录]
"""

import pathlib
import sys

import pack_deb

VERSION = "1.0.0"
REPO_URL = "https://dotnetage.github.io/ratom"
KEYRING = "/usr/share/keyrings/ratom-archive-keyring.gpg"
KEYRING_IN_TAR = "./" + KEYRING.lstrip("/")
SOURCES = f"deb [signed-by={KEYRING}] {REPO_URL} ./\n"

CONTROL = f"""Package: ratom-archive
Version: {VERSION}
Architecture: all
Maintainer: Ray <csharp2002@hotmail.com>
Homepage: https://github.com/DotNetAge/ratom
Section: admin
Priority: optional
Description: APT repository configuration for ratom
 Installs the ratom archive signing key and enables the signed
 third-party repository. After this, `apt install ratom` works like
 any other package: upgrades arrive through `apt upgrade`.
"""


def main() -> None:
    outdir = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "dist")
    key = pathlib.Path("apt-key.gpg")
    if not key.is_file():
        sys.exit(f"找不到公钥: {key}")

    entries = [
        (KEYRING_IN_TAR, str(key), 0o644),
        ("./etc/apt/sources.list.d/ratom.list", SOURCES.encode(), 0o644),
    ]
    data_tar = pack_deb.tar_xz(entries)
    control_tar = pack_deb.tar_xz([("./control", CONTROL.encode(), 0o644)])
    package = pack_deb.ar_archive(
        [
            ("debian-binary", b"2.0\n"),
            ("control.tar.xz", control_tar),
            ("data.tar.xz", data_tar),
        ]
    )
    outdir.mkdir(parents=True, exist_ok=True)
    out = outdir / f"ratom-archive_{VERSION}_all.deb"
    out.write_bytes(package)
    print(f"{out} ({len(package)} 字节)")


if __name__ == "__main__":
    main()
