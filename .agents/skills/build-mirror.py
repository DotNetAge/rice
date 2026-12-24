#!/usr/bin/env python3
"""把指南文档生成为技能镜像：front matter + 带行号区间的目录 + 正文。

行号用不动点迭代校准：目录行数变化会整体平移正文，迭代到稳定为止。
"""
import re
import sys

UPDATED = "2026-12-24"

HEADING = re.compile(r"^(#{1,3})\s+(.*)$")


def scan(lines):
    out = []
    fence = False
    for i, line in enumerate(lines):
        if line.startswith("```"):
            fence = not fence
            continue
        if fence:
            continue
        m = HEADING.match(line)
        if m:
            out.append((i, len(m.group(1)), m.group(2).strip()))
    return out


def toc(body, offset):
    hs = scan(body)
    rows = []
    for n, (i, level, title) in enumerate(hs):
        if level == 1:
            continue
        end = len(body) - 1
        for j, lv, _ in hs[n + 1 :]:
            if lv <= level:
                end = j - 1
                break
        while end > i and not body[end].strip():
            end -= 1
        indent = "  " * (level - 2)
        rows.append(f"{indent}- {title} [L{i + offset + 1}-L{end + offset + 1}]")
    return rows


def build(src, dst):
    body = open(src, encoding="utf-8").read().splitlines()
    offset = 0
    for _ in range(30):
        rows = toc(body, offset)
        nxt = 4 + len(rows)  # --- / updated / --- / "## 目录" / 目录行 / 空行
        if nxt == offset:
            break
        offset = nxt
    rows = toc(body, offset)
    content = ["---", f"updated: {UPDATED}", "---", "## 目录", *rows, ""]
    open(dst, "w", encoding="utf-8").write("\n".join(content + body) + "\n")
    print(f"{dst}: {len(content) + len(body)} 行")


if __name__ == "__main__":
    build(sys.argv[1], sys.argv[2])
