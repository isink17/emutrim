'use strict';

const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const root = join(__dirname, '..', '..');
const npm = JSON.parse(readFileSync(join(__dirname, '..', 'package.json'), 'utf8'));
const cargo = readFileSync(join(root, 'Cargo.toml'), 'utf8');
const cargoVersion = cargo.match(/^version = "([^"]+)"/m)?.[1];
assert.ok(cargoVersion, 'Cargo.toml version missing');
if (process.env.GITHUB_REF_NAME?.startsWith('v')) {
  const tagVersion = process.env.GITHUB_REF_NAME.slice(1);
  assert.equal(npm.version, tagVersion, 'npm package version must match release tag');
  assert.equal(cargoVersion, tagVersion, 'Cargo version must match release tag');
} else {
  assert.equal(npm.version, cargoVersion, 'npm package version must match Cargo.toml');
}
