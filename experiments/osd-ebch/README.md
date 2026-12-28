# eBCH OSD campaign

`ebch_osd_awgn_campaign` runs the pinned eBCH(128,64,22) BPSK AWGN grid.
The experiment owns the deterministic block protocol, stopping rule, intervals,
and receipt format. It consumes `gf2-sim::checkpoint`, worker scheduling and
`gf2-coding` encoders, channels and OSD decoders.

Build the executable and its adjacent `.build.json` in a directory outside
the checkout. The builder uses Python 3.11 or newer, the pinned Rust compiler
and cached Cargo dependencies. It runs offline in a fresh temporary target
so that every compiler invocation is visible. Leave the sources unchanged
during the build and unset compiler wrappers.

```bash
out="$(mktemp -d)"
python3 experiments/osd-ebch/build_campaign.py "$out"
"$out/ebch_osd_awgn_campaign" \
    --checkpoint "$out/checkpoint.json" --receipt "$out/receipt.json"
```

Move the executable and its record together. Each invocation verifies the
executable digest before opening a checkpoint. The producer uses the build's
inputs even when the original checkout has moved or changed. For the command
reference, `cargo run -p osd-ebch -- --help` works without a build record.

Resume compares the campaign grid, seed, stopping rule, intervals, schema,
observed host and RNG, and the producing build's measurement inputs: the
compiler, its effective flags, the features, locked registry dependencies,
generated inputs, environment reads, and the bytes of every local file the
compiler's dependency files list. Any edit to such a file, comments included,
refuses the resume. The error names the revision the checkpoint records: check
it out, build it and resume from that build. Start campaigns from a clean
checkout, so that this revision contains the compiled sources.

The invocation history records the build revision and dirty state, executable
digest, raw reference document and source digests, and exact arguments for
each contributor. The reference document supplies provenance. The grid runs
from constants in the executable. If a checkpoint lacks a build identity,
keep it with its original producer or select a new checkpoint path.

`experiments/osd-ebch/src/provenance.rs` defines the campaign serialization
under @/issue/779d1926, using identity types from `experiments-common`.
