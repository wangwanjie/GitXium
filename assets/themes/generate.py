#!/usr/bin/env python3
"""Writes the built-in themes next to this file. The outputs are committed; run it after changing a palette.

    assets/themes/generate.py

A palette names the colors that give a theme its character, everything else is derived. "wash" are the two ends of the
gradient behind the window: the title bar at the top and the side bar at the bottom. Text that would be hard to read is
an error, so a palette cannot be merged with it.
"""

import json
import pathlib

HERE = pathlib.Path(__file__).parent
# WCAG AA for normal text
READABLE = 4.5

SIGNS = {
    "light": dict(red="#CC3340", green="#17824A", yellow="#9A6200", blue="#2F6BD8", magenta="#9A3FB5", cyan="#0C7A86"),
    "dark": dict(red="#FF7F86", green="#63D29A", yellow="#F0C069", blue="#7FB0FF", magenta="#D59BF5", cyan="#62D0DC"),
}

# lanes: the colors of the graph; the first one is that of the main line
PALETTES = {
    "daylight": dict(
        name="Daylight", mode="light", background="#FFFFFF", text="#1A2033", quiet="#586077", line="#E7EAF2",
        wash=("#D5E1FA", "#EDF0F6"), primary="#2D5BE3",
        lanes=("#2D5BE3", "#D24A26", "#0B8457", "#B0379B", "#A06000"),
    ),
    "midnight": dict(
        name="Midnight", mode="dark", background="#181B25", text="#E7EAF3", quiet="#9CA5BA", line="#2A2F3E",
        wash=("#22305A", "#10131C"), primary="#7FA6FF",
        lanes=("#7FA6FF", "#FF9A6B", "#62D5A4", "#E493E6", "#F3C766"),
    ),
    "paper": dict(
        name="Paper", mode="light", background="#FFFCF5", text="#33291F", quiet="#6E604E", line="#ECE3D1",
        wash=("#EEDDBD", "#F4EDDD"), primary="#B04319",
        lanes=("#B04319", "#33658A", "#4F7528", "#86497E", "#8F5F0C"),
        signs=dict(red="#B3372F", green="#4F7528", yellow="#8F5F0C", blue="#33658A", magenta="#86497E", cyan="#2E7A72"),
    ),
    "blossom": dict(
        name="Blossom", mode="light", background="#FFFBFC", text="#38202D", quiet="#77566A", line="#F4E2E9",
        wash=("#FAD0DF", "#F6ECF3"), primary="#C22F64",
        lanes=("#C22F64", "#2F7398", "#8449B5", "#5F7318", "#AD5A14"),
    ),
    "matcha": dict(
        name="Matcha", mode="light", background="#FDFEFA", text="#232E1E", quiet="#53624A", line="#E4EADA",
        wash=("#CFE0B4", "#ECF1E1"), primary="#416F26",
        lanes=("#416F26", "#B04E1A", "#256C8C", "#8C4A86", "#836400"),
    ),
    "sea_salt": dict(
        name="Sea Salt", mode="light", background="#FCFEFE", text="#143039", quiet="#44606B", line="#DDE9EC",
        wash=("#BDE1E5", "#E7F0F1"), primary="#0A6E80",
        lanes=("#0A6E80", "#C94833", "#5558C4", "#2B7849", "#A05C08"),
    ),
    "aurora": dict(
        name="Aurora", mode="dark", background="#18152A", text="#EDEAFB", quiet="#ABA6CB", line="#2E2A4A",
        wash=("#46277A", "#0D2A38"), primary="#6FE3C4",
        lanes=("#6FE3C4", "#B9A0FF", "#FF93B5", "#7FC6FF", "#FFD683"),
    ),
    "ember": dict(
        name="Ember", mode="dark", background="#211B18", text="#F4EBE4", quiet="#B9A89B", line="#3A2F29",
        wash=("#5C2D1A", "#17110F"), primary="#FF9E62",
        lanes=("#FF9E62", "#FFD773", "#8FCBA6", "#F58A97", "#93BCE3"),
    ),
    "graphite": dict(
        name="Graphite", mode="dark", background="#1D1D1F", text="#F3F3F5", quiet="#ABABB3", line="#313135",
        wash=("#36363B", "#141416"), primary="#E9E9EE", tint=0.13,
        lanes=("#E9E9EE", "#8FB8FA", "#F6AE86", "#A9DC98", "#DAACF2"),
    ),
    "abyss": dict(
        name="Abyss", mode="dark", background="#0C1E2F", text="#E0EEF8", quiet="#9AB5C8", line="#1A364C",
        wash=("#0D4662", "#06121D"), primary="#53CDF3",
        lanes=("#53CDF3", "#FFB866", "#7FE3B1", "#FF94A5", "#B0AEFF"),
    ),
    "pine": dict(
        name="Pine", mode="dark", background="#14231D", text="#DFEAE2", quiet="#A0B6AA", line="#253B31",
        wash=("#204A38", "#0B1612"), primary="#67CC9B",
        lanes=("#67CC9B", "#E4C370", "#7EB9DE", "#F18B7C", "#D3A5DA"),
        signs=dict(red="#F18B7C", green="#83D48E", yellow="#E4C370", blue="#7EB9DE", magenta="#D3A5DA", cyan="#6CCBBE"),
    ),
    "neon": dict(
        name="Neon", mode="dark", background="#0C0B16", text="#F7F8FF", quiet="#B3B6D1", line="#2E2C50",
        wash=("#45107A", "#07070F"), primary="#22E6F2",
        lanes=("#22E6F2", "#FF6BF0", "#3DF58F", "#FFE04A", "#6FB2FF"),
        signs=dict(red="#FF6E88", green="#3DF58F", yellow="#FFE04A", blue="#6FB2FF", magenta="#FF6BF0", cyan="#22E6F2"),
    ),
    "solarized_light": dict(
        name="Solarized Light", mode="light", background="#FDF6E3", text="#3A525A", quiet="#50636A", line="#E6DEC8",
        wash=("#E8DFC2", "#EEE8D5"), primary="#1A6CA3",
        lanes=("#1A6CA3", "#BC4312", "#5F6D00", "#BC2A74", "#1B756E"),
        signs=dict(red="#C42926", green="#5F6D00", yellow="#836200", blue="#1A6CA3", magenta="#B52A6F", cyan="#1B756E"),
    ),
    "solarized_dark": dict(
        name="Solarized Dark", mode="dark", background="#002B36", text="#D3DCDC", quiet="#A0B2B5", line="#134250",
        wash=("#0A4454", "#001F28"), primary="#58B1EB",
        lanes=("#58B1EB", "#F08A60", "#A9BC2E", "#F283B4", "#45C4B8"),
        signs=dict(red="#F58480", green="#A9BC2E", yellow="#DBAD30", blue="#58B1EB", magenta="#F283B4", cyan="#45C4B8"),
    ),
    "contrast_light": dict(
        name="High Contrast Light", mode="light", background="#FFFFFF", text="#000000", quiet="#3B3B3B", line="#6E6E6E",
        wash=("#FFFFFF", "#FFFFFF"), primary="#0040B8", flat=True,
        lanes=("#0040B8", "#A33A00", "#005C22", "#6A1396", "#005560"),
        signs=dict(red="#A80012", green="#005C22", yellow="#6B4300", blue="#0040B8", magenta="#6A1396", cyan="#005560"),
    ),
    "contrast_dark": dict(
        name="High Contrast Dark", mode="dark", background="#000000", text="#FFFFFF", quiet="#D6D6D6", line="#8C8C8C",
        wash=("#000000", "#000000"), primary="#7CC0FF", flat=True,
        lanes=("#7CC0FF", "#FFB070", "#6FF0A0", "#F0A0FF", "#FFE45C"),
        signs=dict(red="#FF9A9A", green="#6FF0A0", yellow="#FFE45C", blue="#7CC0FF", magenta="#F0A0FF", cyan="#70EEF5"),
    ),
}


def channels(color):
    return [int(color[at : at + 2], 16) for at in (1, 3, 5)]


def mix(color, other, amount):
    """`amount` of `other` over `color`."""
    pairs = zip(channels(color), channels(other))
    return "#" + "".join(f"{round(one + (two - one) * amount):02X}" for one, two in pairs)


def luminance(color):
    linear = [part / 12.92 if part <= 0.04045 else ((part + 0.055) / 1.055) ** 2.4
              for part in (channel / 255 for channel in channels(color))]
    return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]


def contrast(one, two):
    light, dark = sorted((luminance(one), luminance(two)), reverse=True)
    return (light + 0.05) / (dark + 0.05)


def build(key, palette):
    dark = palette["mode"] == "dark"
    flat = palette.get("flat", False)
    background, text, quiet, line, primary = (palette[k] for k in ("background", "text", "quiet", "line", "primary"))
    top, bottom = palette["wash"]
    signs = palette.get("signs", SIGNS[palette["mode"]])
    lanes = palette["lanes"]
    over = lambda amount: mix(background, text, amount)
    on_color = mix("#000000", primary, 0.12) if dark else "#FFFFFF"
    selected = mix(background, primary, palette.get("tint", 0.20 if dark else 0.12))
    hovered = over(0.06 if dark else 0.04)
    head = mix(background, bottom, 0.5)
    raised = mix(background, text, 0.05) if dark else background
    control = over(0.09) if dark else background
    edge = line if flat else over(0.18 if dark else 0.14)

    def filled(name, color):
        return {
            f"{name}.background": color,
            f"{name}.foreground": on_color,
            f"{name}.hover.background": mix(color, text, 0.12),
            f"{name}.active.background": mix(color, text, 0.22),
        }

    # Lit from above; the lower end is the color itself, so the text on it stays as readable as it was
    lit_end = primary if flat else mix(primary, "#FFFFFF", 0.28 if dark else 0.10)
    lit = primary if flat else f"linear-gradient(180deg, {lit_end}, {primary})"
    colors = {
        "background": background,
        "foreground": text,
        "border": line,
        "accent.background": hovered,
        "accent.foreground": text,
        "muted.background": over(0.08 if dark else 0.05),
        "muted.foreground": quiet,
        **filled("primary", primary),
        "button.background": control,
        "button.foreground": text,
        "button.hover.background": mix(control, text, 0.05),
        "button.active.background": mix(control, text, 0.10),
        "button.primary.background": lit,
        "button.primary.foreground": on_color,
        "button.primary.hover.background": mix(primary, text, 0.12),
        "button.primary.active.background": mix(primary, text, 0.22),
        "secondary.background": over(0.08 if dark else 0.05),
        "secondary.foreground": text,
        "secondary.hover.background": over(0.12 if dark else 0.09),
        "secondary.active.background": over(0.17 if dark else 0.14),
        "sidebar.background": bottom,
        "sidebar.foreground": text,
        "sidebar.border": line,
        "sidebar.accent.background": selected,
        "sidebar.accent.foreground": text,
        "sidebar.primary.background": primary,
        "sidebar.primary.foreground": on_color,
        "popover.background": raised,
        "popover.foreground": text,
        "group_box.background": head,
        "group_box.foreground": text,
        "list.background": background,
        "list.hover.background": hovered,
        "list.active.background": selected,
        "list.active.border": primary,
        "list.even.background": background,
        "list.head.background": head,
        "list.highlight.foreground": primary,
        "table.background": background,
        "table.head.background": head,
        "table.head.foreground": quiet,
        "table.active.background": selected,
        "table.active.border": primary,
        "table.hover.background": hovered,
        "table.even.background": background,
        "table.row.border": line,
        "tab_bar.background": head,
        "tab.background": head,
        "tab.foreground": quiet,
        "tab.active.background": raised,
        "tab.active.foreground": text,
        "tab_bar.segmented.background": over(0.08 if dark else 0.05),
        "title_bar.background": top,
        "title_bar.border": line,
        "status_bar.background": bottom,
        "status_bar.border": line,
        "input.border": edge,
        "ring": primary,
        "caret": primary,
        "selection.background": mix(background, primary, 0.34 if dark else 0.26),
        "link": primary,
        "link.hover": mix(primary, text, 0.12),
        "link.active": mix(primary, text, 0.22),
        "scrollbar.background": background + "00",
        "scrollbar.thumb.background": over(0.24),
        "scrollbar.thumb.hover.background": over(0.40),
        "skeleton.background": over(0.08 if dark else 0.05),
        "progress.bar.background": primary,
        "switch.background": over(0.24),
        "overlay": "#00000080" if dark else mix("#000000", text, 0.6) + "4D",
        "window.border": line,
        "drag.border": primary,
        "drop_target.background": primary + "22",
        **{f"chart.{ix}": lane for ix, lane in enumerate(lanes, 1)},
        **{f"base.{sign}": color for sign, color in signs.items()},
        **filled("danger", signs["red"]),
        **filled("success", signs["green"]),
        **filled("warning", signs["yellow"]),
        **filled("info", signs["blue"]),
    }
    soft = lambda color: mix(background, color, 0.18 if dark else 0.12)
    marks = {
        "created": "green", "deleted": "red", "modified": "yellow", "error": "red", "warning": "yellow",
        "info": "blue", "success": "green", "hint": "cyan",
    }
    highlight = {
        "editor.foreground": text,
        "editor.background": background,
        "editor.active_line.background": hovered,
        "editor.line_number": quiet,
        "editor.active_line_number": text,
        "editor.invisible": line,
        "conflict": signs["red"],
        "renamed": signs["cyan"],
        "ignored": quiet,
        "hidden": quiet,
    }
    for mark, sign in marks.items():
        highlight[mark] = signs[sign]
        highlight[f"{mark}.background"] = soft(signs[sign])
        if mark in ("error", "warning", "info", "success", "hint"):
            highlight[f"{mark}.border"] = signs[sign]
    inks = {
        signs["yellow"]: ("attribute", "number"),
        signs["magenta"]: ("boolean", "constant", "keyword"),
        signs["blue"]: ("constructor", "function", "link_text"),
        signs["green"]: ("string", "text.literal"),
        signs["cyan"]: ("link_uri", "string.escape", "string.regex", "string.special", "string.special.symbol", "type"),
        signs["red"]: ("tag", "variable.special"),
        text: ("embedded", "property"),
    }
    syntax = {token: {"color": color} for color, tokens in inks.items() for token in tokens}
    syntax["comment"] = syntax["comment.doc"] = {"color": quiet, "font_style": "italic"}
    syntax["title"] = {"color": text, "font_weight": 600}
    highlight["syntax"] = dict(sorted(syntax.items()))

    def check(what, color, behind, least=READABLE):
        reached = contrast(color, behind)
        if reached < least:
            problems.append(f"{key}: {what} {color} on {behind} has a contrast of {reached:.2f}, not {least}")

    for behind in (background, top, bottom, selected, hovered, raised, head):
        check("text", text, behind, 6)
        check("quiet text", quiet, behind)
    check("text on the primary color", on_color, primary)
    check("text on the lit end of a button", on_color, lit_end, 4)
    for behind in (background, bottom, top):
        check("primary", primary, behind, 3)
    for ix, lane in enumerate(lanes, 1):
        check(f"lane {ix}", lane, background, 3)
        # Names of branches are written in a stronger tone of their lane, on a tint of it (see common::ref_badge)
        check(f"name in lane {ix}", mix(lane, text, 0.25), mix(background, lane, 0.13))
    for sign, color in signs.items():
        check(sign, color, background)
        check(sign, color, soft(color), 3.8)

    name = f"GitXium {palette['name']}"
    theme = {
        "name": name, "mode": palette["mode"], "font.size": 15, "mono_font.size": 12.5,
        "radius": 7, "radius.lg": 11, "shadow": not flat, "colors": colors, "highlight": highlight,
    }
    return {"name": name, "author": "GitXium", "themes": [theme]}


problems = []
themes = {key: build(key, palette) for key, palette in PALETTES.items()}
if problems:
    raise SystemExit("\n".join(problems))
for key, theme in themes.items():
    written = json.dumps(theme, indent=2)
    (HERE / f"{key.replace('_', '-')}.json").write_text(written + "\n")
print(f"{len(PALETTES)} themes written")
