# Bundle BCHN's Libauth VMB vectors (src/test/data/vmb_tests) and expected metrics into one JSON-lines file.
import json, glob, os, sys
src, out = sys.argv[1], sys.argv[2]
metrics = {}
for p, i, ts, es, m in json.load(open(os.path.join(src, 'libauth_expected_test_metrics.json'))):
    metrics[(p, i, ts, es)] = m
L = {'standard': 'S', 'nonstandard': 'N', 'invalid': 'I'}
n = 0
with open(out, 'w') as o:
    for d in sorted(glob.glob(os.path.join(src, 'vmb_tests', 'bch_*'))):
        _, year, std = os.path.basename(d).split('_')
        so = set()
        files = sorted(glob.glob(os.path.join(d, '*.json')))
        for f in files:
            if f.endswith('scriptonly.json'):
                so |= set(json.load(open(f)))
        for f in files:
            name = os.path.basename(f)
            if name.endswith('_results.json') or name.endswith('scriptonly.json'):
                continue
            for t in json.load(open(f)):
                ident, desc, stack, script, tx, utxos = t[:6]
                inp = t[6] if len(t) > 6 else 0
                ts = L[std]
                o.write(json.dumps([year, ts, ident, desc, tx, utxos, inp, ident in so,
                                    metrics.get((year, ident, ts, 'S')), metrics.get((year, ident, ts, 'N')), name],
                                   separators=(',', ':')) + '\n')
                n += 1
print(n)
