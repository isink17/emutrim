'use strict';

const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const { existsSync } = require('node:fs');
const { join } = require('node:path');
const launcher = join(__dirname, '..', 'bin', 'emutrim.js');

const supported = {
  'win32-x64': 'emutrim.exe',
  'darwin-arm64': 'emutrim',
};
const target = `${process.platform}-${process.arch}`;
if (supported[target]) {
  const binary = join(__dirname, '..', 'vendor', supported[target]);
  assert.ok(existsSync(binary), `missing bundled binary for ${target}`);
  const result = spawnSync(process.execPath, [launcher, '--help'], { encoding: 'utf8' });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /Usage|Commands|EmuTrim/i);
} else {
  for (const name of Object.values(supported)) {
    assert.ok(existsSync(join(__dirname, '..', 'vendor', name)), `missing bundled binary ${name}`);
  }
  const result = spawnSync(process.execPath, [launcher, '--help'], { encoding: 'utf8' });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /does not support npm platform/);
}
