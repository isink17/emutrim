#!/usr/bin/env node
'use strict';

const { spawn } = require('node:child_process');
const { existsSync } = require('node:fs');
const { join } = require('node:path');

const target = `${process.platform}-${process.arch}`;
const executable = {
  'win32-x64': 'emutrim.exe',
  'darwin-arm64': 'emutrim',
}[target];

if (!executable) {
  console.error(`EmuTrim does not support npm platform ${target}. Supported platforms: win32-x64, darwin-arm64.`);
  process.exit(1);
}

const binary = join(__dirname, '..', 'vendor', executable);
if (!existsSync(binary)) {
  console.error(`EmuTrim binary for ${target} is missing from this package.`);
  process.exit(1);
}

const child = spawn(binary, process.argv.slice(2), { stdio: 'inherit', windowsHide: true });
child.on('error', (error) => {
  console.error(`Unable to start EmuTrim: ${error.message}`);
  process.exitCode = 1;
});
child.on('exit', (code, signal) => {
  if (signal) process.kill(process.pid, signal);
  else process.exitCode = code ?? 1;
});
