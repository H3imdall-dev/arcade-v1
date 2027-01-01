Test vectors from Bitcoin Cash Node (gitlab.com/bitcoin-cash-node/bitcoin-cash-node, commit
4d080a730f4867542bd0adc02ff5cbabb114ec0b, src/test/data/), MIT license:

- script_tests.json, sighash.json: unchanged.
- vmb_tests.jsonl.zst (not in this repository, 4.9 MB; make it to run tests/bchn_vmb.rs): the Libauth VMB vectors BCHN runs (src/test/data/vmb_tests/bch_{2022,2023,2025,2026}_
  {standard,nonstandard,invalid}/*.vmb_tests.json and *.scriptonly.json, 90,001 vectors) with BCHN's
  libauth_expected_test_metrics.json, one JSON array per line: [pack, kind S/N/I, id, description, tx hex, spent
  outputs hex, input, scriptonly, metrics in standard mode, metrics in nonstandard mode, file]. Made by mkvmb.py
  (`python3 mkvmb.py <bchn>/src/test/data vmb_tests.jsonl && zstd -19 vmb_tests.jsonl -o vmb_tests.jsonl.zst`).
