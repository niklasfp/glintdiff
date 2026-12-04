// Optional developer tooling: builds `glintdiff`, then starts MCP Inspector with `glintdiff mcp`
// attached as a stdio server, so the review tools can be listed and called by hand in a browser.
// See README.md in this directory for prerequisites and settings.
//
//   aspire run --apphost tools/mcp-inspector/apphost.mts

import { randomBytes } from 'node:crypto';
import path from 'node:path';

import { createBuilder } from './.aspire/modules/aspire.mjs';

const inspectorVersion = '2.17.0';

// Settings are environment variables; an empty value counts as unset.
const setting = (name: string): string | undefined => process.env[name] || undefined;

const checkout = path.resolve(import.meta.dirname, '..', '..');

// Cargo resolves a relative CARGO_TARGET_DIR against its working directory, which is the checkout.
const targetDir = path.resolve(checkout, setting('CARGO_TARGET_DIR') ?? 'target');
const glintdiff = path.join(targetDir, 'debug', process.platform === 'win32' ? 'glintdiff.exe' : 'glintdiff');

// The Inspector spawns the server in its own working directory, so hand it an absolute path.
// A relative GLINTDIFF_REPO resolves against the checkout, wherever `aspire` was started.
const reviewRepo = path.resolve(checkout, setting('GLINTDIFF_REPO') ?? '.');

const serverArgs = ['--repo', reviewRepo];
const baseRef = setting('GLINTDIFF_BASE');
if (baseRef) {
  serverArgs.push('--base', baseRef);
}
const mode = setting('GLINTDIFF_MODE');
if (mode) {
  serverArgs.push('--mode', mode);
}
serverArgs.push('mcp');

// A fresh token per run. It lives only in this process, the Inspector's environment and the
// dashboard link; nothing writes it to disk.
const token = randomBytes(32).toString('hex');

const builder = await createBuilder();

const build = await builder.addExecutable('glintdiff-build', 'cargo', checkout, [
  'build',
  '--locked',
  '-p',
  'glintdiff-cli',
]);

// Everything after `--` is the stdio server command line the Inspector spawns on Connect.
// The Inspector also binds 6275 and 6278 for its MCP Apps helpers; those two are not configurable
// here, so the UI port stays fixed as well and one instance runs at a time.
await builder
  .addExecutable('mcp-inspector', 'npx', checkout, [
    '-y',
    `@modelcontextprotocol/inspector@${inspectorVersion}`,
    glintdiff,
    '--',
    ...serverArgs,
  ])
  .withHttpEndpoint({ port: 6274, env: 'CLIENT_PORT', isProxied: false })
  .withEnvironment('MCP_INSPECTOR_API_TOKEN', token)
  .withEnvironment('MCP_AUTO_OPEN_ENABLED', 'false')
  .withHttpHealthCheck({ path: '/' })
  .withUrlForEndpoint('http', async (url) => {
    url.url += `/?MCP_INSPECTOR_API_TOKEN=${token}`;
    url.displayText = 'MCP Inspector';
  })
  .waitForCompletion(build);

await builder.build().run();
