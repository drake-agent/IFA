import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

// A fake IFA_BIN with a gate controlled by the parent test across a process boundary.
export function heldRunner(stateDir) {
  const bin = join(stateDir, 'fake-ifa');
  const log = join(stateDir, 'calls');
  const gate = join(stateDir, 'release');
  writeFileSync(bin, `#!/bin/sh
echo "$*" >> "$IFA_FLEET_STATE_DIR/calls"
ticks=0
while [ ! -f "$IFA_FLEET_STATE_DIR/release" ]; do
  ticks=$((ticks + 1))
  [ "$ticks" -lt 500 ] || exit 1
  sleep 0.02
done
echo '{"ok":true,"outcome":"done"}'
`, { mode: 0o755 });
  return {
    bin,
    async waitForStart() {
      for (let i = 0; i < 250 && !existsSync(log); i++) await delay(20);
      if (!existsSync(log)) throw new Error('fake runner did not start');
    },
    release: () => writeFileSync(gate, ''),
    calls: () => readFileSync(log, 'utf8').trim().split('\n'),
  };
}
