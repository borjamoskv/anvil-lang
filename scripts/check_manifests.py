"""Check both successful builds and examples which must emit no artifacts."""

import json
import re
import subprocess
import sys
from pathlib import Path

REJECTIONS = {
    "Parse error": {"firedancer_store_partition_leak"},
    "Type checking failed": {
        "arena_alloc_dynamic_struct", "k2_mempool_bandit_strike", "uniswap_ingested",
    },
    "Cannot build: verification failed": {
        "amm_pool", "arena_alloc", "bitflow_drift", "bounty_hunter",
        "firedancer_ghosting_strike", "flashloan", "k2_close_factor_bypass",
        "k2_verification_strike", "loops", "oracle_manipulation", "reentrancy",
        "ssa", "stress_test", "token", "vacuous", "vault", "while_loops",
    },
}


def main(binary: Path, dest: Path) -> None:
    expected = {name: msg for msg, names in REJECTIONS.items() for name in names}
    sources = sorted(Path("examples").glob("*.anv"))
    missing = expected.keys() - {p.stem for p in sources}
    if missing:
        raise SystemExit(f"Missing negative examples: {sorted(missing)}")
    dest.mkdir(parents=True, exist_ok=False)
    built = 0
    for source in sources:
        output = dest / source.stem
        before = set(dest.iterdir())
        proc = subprocess.run(
            [binary, "build", source, "-o", output], capture_output=True, text=True, timeout=120
        )
        reason = expected.get(source.stem)
        if reason:
            if proc.returncode != 1 or reason not in proc.stderr or set(dest.iterdir()) != before:
                raise SystemExit(f"{source}: expected {reason} with no artifacts\n{proc.stderr}")
            print(f"{source}: rejected ({reason})")
            continue
        if proc.returncode or not output.with_suffix(".rs").stat().st_size:
            raise SystemExit(f"{source}: expected a successful build\n{proc.stderr}")
        manifest = json.loads(output.with_suffix(".cortex_manifest.json").read_text())
        proofs = manifest["functions"]
        if not (
            manifest["source_file"] == str(source)
            and manifest["total_failed"] == 0
            and manifest["total_proven"] == len(proofs) > 0
            and all(p["verified"] is True and re.fullmatch("[0-9a-f]{64}", p["proof_hash"]) for p in proofs)
        ):
            raise SystemExit(f"{source}: invalid verification manifest")
        print(f"{source}: verified ({len(proofs)} proofs)")
        built += 1
    if not built:
        raise SystemExit("No positive examples verified")
    print(f"{built} verified builds, {len(expected)} expected rejections")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(), Path(sys.argv[2]))
