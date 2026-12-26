#!/usr/bin/env python3
"""Makes GitXiumSymbols.ttf from SymbolsNerdFontMono-Regular.ttf of Nerd Fonts 3.5.1 (MIT, see LICENSE-NERD-FONTS).

    assets/fonts/generate.py SymbolsNerdFontMono-Regular.ttf

Needs fonttools. GPUI does not load a font without the letter "m", so an empty one is added. Only the characters for
private use are kept, and the name is another one, because the original may be installed as well.
"""

import pathlib
import sys

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.ttLib.tables._g_l_y_f import Glyph

FAMILY = "GitXium Symbols"


def is_private(character):
    return 0xE000 <= character <= 0xF8FE or 0xF0000 <= character <= 0xFFFFD


def main(source):
    font = TTFont(source)
    font["glyf"]["gitxium.m"] = Glyph()
    font["hmtx"]["gitxium.m"] = (font["head"].unitsPerEm, 0)
    font.setGlyphOrder(list(dict.fromkeys([*font.getGlyphOrder(), "gitxium.m"])))
    for table in font["cmap"].tables:
        if table.isUnicode():
            table.cmap[ord("m")] = "gitxium.m"
    options = subset.Options()
    options.hinting = False
    options.name_IDs = ["*"]
    options.notdef_outline = True
    kept = [character for character in font.getBestCmap() if is_private(character)]
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=[*kept, ord("m")])
    subsetter.subset(font)
    names = {1: FAMILY, 3: f"{FAMILY} 3.5.1", 4: FAMILY, 6: FAMILY.replace(" ", ""), 16: FAMILY}
    for record in font["name"].names:
        if record.nameID in names:
            record.string = names[record.nameID]
    font.save(pathlib.Path(__file__).with_name("GitXiumSymbols.ttf"))


main(sys.argv[1])
