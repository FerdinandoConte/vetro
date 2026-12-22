"""Picks one shard of the deletion mutants for .github/workflows/mutants.yml and writes a cargo-mutants config for it.

usage: cargo mutants --list --json | python shard.py SHARD SHARDS CONFIG [MISSED.txt ...]

A deletion mutant removes a function body, a match arm or a struct field; operator swaps are left out.
With MISSED files, only the mutants named in them are kept. Prints how many mutants the shard has: with 0 the
config must not be used, because an empty filter tests everything.
"""

import json
import re
import sys

DELETIONS = {"FnValue", "MatchArm", "StructField"}


def main(shard, shards, config, *missed):
    listed = json.load(sys.stdin)
    names = sorted({m["name"] for m in listed if m["genre"] in DELETIONS})
    if missed:
        keep = set()
        for path in missed:
            with open(path, encoding="utf-8") as f:
                keep |= set(f.read().splitlines()) - {""}
        unknown = keep - {m["name"] for m in listed}
        assert not unknown, f"not in the mutant list: {sorted(unknown)[:5]}"
        names = sorted(keep & set(names))
    # Round robin, so neighbours (same file, same cost) spread over the shards.
    mine = names[int(shard) :: int(shards)]
    with open(config, "w", encoding="utf-8") as f:
        # A JSON string is a valid TOML basic string.
        json_list = json.dumps([f"^{re.escape(n)}$" for n in mine])
        f.write(f"examine_re = {json_list}\n")
    print(len(mine), end="")


main(*sys.argv[1:])
