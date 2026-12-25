/** Shared by the operator commands in this directory. */
import { closeSync, mkdirSync, openSync, rmSync } from 'node:fs';
import { dirname } from 'node:path';
import { parseArgs } from 'node:util';

/** Read, change and replace `file` in `work`, while no other command does. */
export function withLock(file, work) {
  mkdirSync(dirname(file), { recursive: true });
  const lock = `${file}.lock`;
  try {
    closeSync(openSync(lock, 'wx'));
  } catch (error) {
    if (error.code !== 'EEXIST') throw error;
    throw new Error(`another command is changing ${file}; if none is running, delete ${lock}`);
  }
  try {
    return work();
  } finally {
    rmSync(lock, { force: true });
  }
}

/** Like `parseArgs`, which lets the last of several values win without a word. */
export function parseOnce(config) {
  const { values, positionals, tokens } = parseArgs({ ...config, tokens: true });
  const names = tokens.filter(token => token.kind === 'option').map(token => token.name);
  const repeated = names.find((name, index) => names.indexOf(name) !== index);
  if (repeated) throw new Error(`--${repeated} is given twice`);
  return { values, positionals };
}
