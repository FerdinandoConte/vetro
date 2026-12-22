"""usage: python survivors.py CONFIG MISSED.txt...

Writes a cargo-mutants config that keeps only the mutants named in the MISSED files (one name per line).
cargo-mutants 27.1.0 does not apply name filters to struct-field mutants: those run in every stage.
"""

import json
import re
import sys

names = set()
for path in sys.argv[2:]:
    with open(path, encoding="utf-8") as f:
        names |= set(f.read().splitlines()) - {""}
assert names, "no survivors: an empty filter would test everything"
with open(sys.argv[1], "w", encoding="utf-8") as f:
    # A JSON list of strings is a valid TOML array.
    f.write(f"examine_re = {json.dumps([f'^{re.escape(n)}$' for n in sorted(names)])}\n")
print(len(names), "survivors")
