#!/usr/bin/env python3
"""Cut the display font down to the characters used in headings. Run it after changing a heading.

Usage: subset_font.py ResourceHanRoundedCN-Heavy.ttf
Needs fonttools and brotli. The font: https://github.com/CyanoHao/Resource-Han-Rounded (OFL 1.1)
"""

import re
import string
import subprocess
import sys
from pathlib import Path

SITE = Path(__file__).resolve().parents[1]


def main() -> None:
    page = (SITE / "index.html").read_text()
    headings = re.findall(r"<h[123][^>]*>(.*?)</h[123]>", page, re.S)
    characters = set("".join(re.sub(r"<[^>]+>", "", heading) for heading in headings))
    characters |= set(string.ascii_letters + string.digits + string.punctuation + " ，。")
    subprocess.run(
        [
            "pyftsubset",
            sys.argv[1],
            f"--text={''.join(sorted(characters))}",
            "--flavor=woff2",
            "--layout-features=kern",
            f"--output-file={SITE / 'assets/fonts/display.woff2'}",
        ],
        check=True,
    )


if __name__ == "__main__":
    main()
