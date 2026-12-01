import assert from 'node:assert/strict';
import { readdir, readFile, stat } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');

async function filesUnder(directory) {
  // Generated rustdoc has its own assets and scripts; validate authored site pages here.
  const entries = (await readdir(directory, { withFileTypes: true }))
    .filter((entry) => directory !== ROOT || entry.name !== 'api');
  const nested = await Promise.all(entries.map((entry) => {
    const path = resolve(directory, entry.name);
    return entry.isDirectory() ? filesUnder(path) : [path];
  }));
  return nested.flat();
}

test('landing page exposes its primary navigation and theme controls', async () => {
  const html = await readFile(resolve(ROOT, 'index.html'), 'utf8');
  assert.match(html, /<main id="top" tabindex="-1">/);
  assert.match(html, /aria-label="Primary navigation"/);
  assert.match(html, /class="nav-toggle"/);
  assert.match(html, /class="theme-toggle"/);
  assert.match(html, /src="\.\/site\.js"/);
  assert.match(html, /href="\.\/docs\/index\.html"/);
});

test('landing page separates alpha, source-only, and future capabilities', async () => {
  const html = await readFile(resolve(ROOT, 'index.html'), 'utf8');
  assert.match(html, /id="model"/);
  assert.match(html, /id="architecture"/);
  assert.match(html, /class="lane-map"/);
  assert.match(html, /<h3><span><\/span>In the alpha<\/h3>/);
  assert.match(html, /<h3><span><\/span>In source builds<\/h3>/);
  assert.match(html, /<h3><span><\/span>Not yet<\/h3>/);
  assert.match(html, /hosted pilot is invite-only/);
});

// Top-level commands of the published v0.1.0-alpha.2 CLI (`sorrel --help`).
// The release is immutable, so commands labelled Alpha must come from this set.
const ALPHA_COMMANDS = new Set([
  'init', 'status', 'diff', 'log', 'change', 'lane', 'stack', 'slice', 'workflow',
  'policy', 'grant', 'secret', 'env', 'run', 'remote', 'push', 'pull', 'merge', 'git',
]);

function sorrelCommands(text) {
  return [...text.matchAll(/(?:^|\$ )sorrel ([a-z-]+)/gm)].map((match) => match[1]);
}

test('commands labelled Alpha exist in the published alpha CLI', async () => {
  const html = await readFile(resolve(ROOT, 'index.html'), 'utf8');
  const tagged = [...html.matchAll(/<li><code>([^<]+)<\/code><span class="avail avail-(alpha|source)">/g)];
  assert.ok(tagged.length >= 8, 'expected tagged loop commands');
  for (const [, command, availability] of tagged) {
    if (availability !== 'alpha') continue;
    for (const name of sorrelCommands(command)) {
      assert.ok(ALPHA_COMMANDS.has(name), `${command} is labelled Alpha but is not an alpha command`);
    }
  }
  // Source-only commands must not be presented as alpha features.
  for (const [, command, availability] of tagged) {
    if (/^sorrel (workspace|checkpoint|undo|operation)\b/.test(command)) {
      assert.equal(availability, 'source', `${command} must be labelled Source`);
    }
  }

  const quickstart = /<div class="terminal-card"[\s\S]*?<pre[^>]*><code>([\s\S]*?)<\/code><\/pre>/.exec(html)?.[1];
  assert.ok(quickstart, 'missing quickstart terminal');
  const text = quickstart.replace(/<[^>]+>/g, '');
  assert.match(text, /releases\/download\/v0\.1\.0-alpha\.2\/sorrel-cli-installer\.sh/);
  const used = sorrelCommands(text);
  assert.ok(used.length > 0);
  for (const name of used) assert.ok(ALPHA_COMMANDS.has(name), `quickstart uses non-alpha command ${name}`);
});

test('every page uses the current Sorrel logo for its brand and favicon', async () => {
  const htmlFiles = (await filesUnder(ROOT)).filter((path) => path.endsWith('.html'));

  for (const htmlFile of htmlFiles) {
    const html = await readFile(htmlFile, 'utf8');
    assert.match(html, /<link rel="icon" href="(?:\.\.\/|\.\/)assets\/logo\.svg" type="image\/svg\+xml">/);
    assert.match(html, /<img class="brand-logo" src="(?:\.\.\/|\.\/)assets\/logo\.svg" alt="" aria-hidden="true">/);
  }
});

test('every page exposes keyboard and compact-navigation controls', async () => {
  const htmlFiles = (await filesUnder(ROOT)).filter((path) => path.endsWith('.html'));

  for (const htmlFile of htmlFiles) {
    const html = await readFile(htmlFile, 'utf8');
    const skipTarget = /<a class="skip-link" href="#([^"]+)">Skip to main content<\/a>/.exec(html)?.[1];
    assert.ok(skipTarget, `${htmlFile}: missing skip link`);
    assert.match(html, new RegExp(`<main[^>]*id="${skipTarget}"[^>]*tabindex="-1"`));
    assert.match(html, /<button class="nav-toggle"[^>]*aria-expanded="false"[^>]*aria-controls="primary-nav"/);
    assert.match(html, /<nav class="nav" id="primary-nav" aria-label="Primary navigation">/);
  }
});

test('documentation pages expose the redesigned reading system', async () => {
  const docsHome = await readFile(resolve(ROOT, 'docs/index.html'), 'utf8');
  const guides = await readFile(resolve(ROOT, 'docs/guides.html'), 'utf8');
  const docsCss = await readFile(resolve(ROOT, 'docs/docs.css'), 'utf8');
  const docsJs = await readFile(resolve(ROOT, 'docs/docs.js'), 'utf8');

  assert.match(docsHome, /class="doc-grid"/);
  assert.match(guides, /class="guides-intro"/);
  assert.match(guides, /class="docs-nav"/);
  assert.match(guides, /aria-live="polite"/);
  assert.match(docsCss, /\.docs-layout\s*{/);
  assert.match(docsCss, /\.docs-nav\s*{/);
  assert.match(docsJs, /window\.addEventListener\("popstate"/);
  assert.match(docsJs, /assignHeadingIds\(root\)/);
  assert.match(docsJs, /className = "copy-block"/);
  assert.match(docsJs, /className = "copy-line"/);
  assert.match(docsJs, /function highlightLine/);
  assert.match(docsJs, /function buildPageToc/);
});

test('every authored documentation page loads shared code and sidebar enhancements', async () => {
  const htmlFiles = (await filesUnder(resolve(ROOT, 'docs')))
    .filter((path) => path.endsWith('.html') && !path.endsWith('guides.html'));

  for (const htmlFile of htmlFiles) {
    const html = await readFile(htmlFile, 'utf8');
    assert.match(html, /src="\.\/docs\.js\?v=0\.1\.0-alpha\.2"/);
  }
});

test('relative HTML assets and page links resolve to files', async () => {
  const htmlFiles = (await filesUnder(ROOT)).filter((path) => path.endsWith('.html'));
  assert.ok(htmlFiles.length > 1, 'expected landing and documentation HTML');

  for (const htmlFile of htmlFiles) {
    const html = await readFile(htmlFile, 'utf8');
    const references = [...html.matchAll(/(?:href|src)="([^"]+)"/g)]
      .map((match) => match[1])
      .filter((reference) =>
        !reference.startsWith('#') &&
        !reference.startsWith('?') &&
        !reference.startsWith('http:') &&
        !reference.startsWith('https:') &&
        !reference.startsWith('data:'),
      );

    for (const reference of references) {
      const clean = reference.split(/[?#]/, 1)[0];
      // Rustdoc is an optional local build and is intentionally not committed.
      if (clean.includes('/api/sorrel-core/')) continue;
      const target = clean.startsWith('/')
        ? resolve(ROOT, clean.slice(1))
        : resolve(dirname(htmlFile), clean);
      const info = await stat(target).catch(() => null);
      assert.ok(info?.isFile(), `${htmlFile}: missing ${reference}`);
    }
  }
});
