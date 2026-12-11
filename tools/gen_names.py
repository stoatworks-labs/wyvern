"""Write crates/wyvern/src/names_data.rs: canonical decompositions and combining classes,
from the Unicode Character Database as this Python carries it."""
import sys
import unicodedata

out = sys.argv[1]
dec = []
for cp in range(0x110000):
    if 0xAC00 <= cp <= 0xD7A3 or 0xD800 <= cp <= 0xDFFF:
        continue
    ch = chr(cp)
    d = unicodedata.decomposition(ch)
    if d and not d.startswith("<"):
        dec.append((cp, unicodedata.normalize("NFD", ch)))
runs = []
for cp in range(0x110000):
    if 0xD800 <= cp <= 0xDFFF:
        continue
    c = unicodedata.combining(chr(cp))
    if not c:
        continue
    if runs and runs[-1][1] == cp - 1 and runs[-1][2] == c:
        runs[-1][1] = cp
    else:
        runs.append([cp, cp, c])
esc = lambda s: "".join("\\u{%X}" % ord(c) for c in s)  # noqa: E731
lines = [
    "//! Canonical decompositions and combining classes of Unicode %s." % unicodedata.unidata_version,
    "//!",
    "//! Generated from the Unicode Character Database as Python's `unicodedata` carries it",
    "//! (the script is in the README, under Names). Not edited by hand.",
    "",
    "/// The version of Unicode these tables are of.",
    "#[allow(dead_code)]",
    "pub const UNICODE: &str = \"%s\";" % unicodedata.unidata_version,
    "",
    "/// Every character with a canonical decomposition, and that decomposition in full",
    "/// (Hangul syllables are left out: they decompose by arithmetic). In code point order.",
    "#[rustfmt::skip]",
    "pub static DECOMPOSED: &[(u32, &str)] = &[",
]
row = []
for cp, full in dec:
    row.append("(0x%X, \"%s\")" % (cp, esc(full)))
    if len(row) == 6:
        lines.append("    " + ", ".join(row) + ",")
        row = []
if row:
    lines.append("    " + ", ".join(row) + ",")
lines += ["];", "", "/// Runs of characters with one combining class other than 0: first, last, class.", "#[rustfmt::skip]", "pub static COMBINING: &[(u32, u32, u8)] = &["]
row = []
for a, b, c in runs:
    row.append("(0x%X, 0x%X, %d)" % (a, b, c))
    if len(row) == 8:
        lines.append("    " + ", ".join(row) + ",")
        row = []
if row:
    lines.append("    " + ", ".join(row) + ",")
lines += ["];", ""]
open(out, "w").write("\n".join(lines))
print(unicodedata.unidata_version, len(dec), "decompositions,", len(runs), "runs of combining marks,", sum(len(x) + 1 for x in lines) // 1024, "KB")
