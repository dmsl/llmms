#!/bin/sh
# Every check, one after another. Needs the models in ../../models, models-llama and zoo/.
cd /data/ade3-cache/llmms-node/rust/node
D=/data/ade3-cache/llmms-node
L=$D/vendor/runtime/meshllm-native-runtime-linux-x86_64-cpu/lib
export LLMMS_ENGINE=$L LD_LIBRARY_PATH=$L:$D/vendor/syslib/usr/lib/x86_64-linux-gnu
total_ok=0; total_fail=0
for t in test_node test_lookup test_modeldb test_select_parity test_abuse test_api test_chat test_features test_public test_models test_share test_trust test_privacy test_delay test_zoo test_e2e test_churn sim; do
    echo "######## $t"
    python3 -B $t.py > $D/zoo-test/$t.log 2>&1
    code=$?
    ok=$(grep -c '^ok' $D/zoo-test/$t.log); bad=$(grep -c '^FAIL' $D/zoo-test/$t.log)
    total_ok=$((total_ok + ok)); total_fail=$((total_fail + bad))
    echo "exit $code | ok $ok | FAIL $bad"
    grep -E '^FAIL|^failed|^Rust vs|^Traceback' $D/zoo-test/$t.log | cut -c1-300 | head -8
done
python3 - <<'PY'
import json
t = [json.loads(l) for l in open('/data/ade3-cache/llmms-node/zoo-test/sim.log') if l.startswith('{')]
print('sim: answered', sum(p['answered'] for p in t), 'of', sum(p['requests'] for p in t), '| wrong routes',
      sum(p['wrong_routes'] for p in t), '| different words', sum(p['words_differ_from_whole'] for p in t),
      '| extra copies', [p['extra_layer_copies'] for p in t if p['extra_layer_copies']] or 'none')
PY
grep -h -E '^questions [0-9]' $D/zoo-test/test_churn.log
echo "TOTAL ok $total_ok FAIL $total_fail"
echo "left: $(pgrep -c -f '[l]lmms-node serve')"
