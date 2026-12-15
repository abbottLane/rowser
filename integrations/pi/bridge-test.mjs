// Invoked by the Rust opt-in test with an isolated pair of real bridge sockets.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFileSync, readdirSync, statSync, chmodSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';
const require = createRequire(join(process.env.PI_ROOT, 'package.json'));
const load = require('jiti').createJiti(import.meta.url, { alias: { typebox: require.resolve('typebox') } });
const direct = process.argv[2] === 'direct';
const extension = load(direct ? join(process.env.HOME, '.pi/agent/extensions/rowser.ts') : './rowser.ts').default;
const tools = new Map();
let command;
const hooks = {};
const pi = {
  registerTool(tool) { tools.set(tool.name, tool); },
  registerCommand(name, def) { assert.equal(name,'rowser'); command = def; },
  on(name, fn) { hooks[name] = fn; },
};
const messages = [];
const ctx = { mode: 'tui', hasUI: true, ui: {
  input: async () => readFileSync(0, 'utf8').trim(),
  confirm: async title => { assert.match(title, /workspace w9/); return true; },
  notify(message, level) { messages.push({ message, level }); },
  setStatus() {},
} };
const call = async (name, args = {}) => (await tools.get('rowser_'+name).execute('test', args, undefined, undefined, ctx)).content[0];
extension(pi);
assert.equal(tools.size, 13);
assert.equal(tools.has('rowser_pair'), false);
const herdr = process.env.HERDR_ENV === '1';
if (process.argv[2] === 'sibling') {
  assert.match((await call('status')).text, /"scope":"off"/);
  process.exit(0);
}
if (direct) {
  assert.match((await call('status')).text, /"scope":"page"/);
} else {
  await assert.rejects(call('status'), /disconnected/);
  await command.handler('pair', ctx);
  assert.equal(messages[0].level,'info',messages[0].message);
}
const options = {selectedTools:[...tools.keys()], sections:{}};
if (herdr) {
  const dir = join(process.env.HOME, '.pi', 'agent', 'rowser-herdr');
  const [name] = readdirSync(dir);
  const file = join(dir, name);
  assert.equal(statSync(dir).mode & 0o777, 0o700);
  assert.equal(statSync(file).mode & 0o777, 0o600);
  chmodSync(file, 0o644);
  await assert.rejects(call('status'), /disconnected/);
  chmodSync(file, 0o600);
  process.env.HERDR_WORKSPACE_ID = 'w2';
  process.env.HERDR_PANE_ID = 'w2:p1';
  await assert.rejects(call('status'), /disconnected/);
  process.env.HERDR_WORKSPACE_ID = 'w9';
  process.env.HERDR_PANE_ID = 'w9:p1';
  const sibling = spawnSync(process.execPath, [process.argv[1], 'sibling'], {
    env: { ...process.env, HERDR_PANE_ID: 'w9:p2' }, stdio: 'inherit', timeout: 5000,
  });
  assert.equal(sibling.status, 0);
} else {
  await hooks.before_agent_start({systemPromptOptions:options},ctx);
  assert.match(options.sections.rowser_access, /no pages shared/);
}
await hooks.before_agent_start({systemPromptOptions:options},ctx);
assert.match(options.sections.rowser_access, /2 shared · folder · read · screenshots/);
assert.doesNotMatch(options.sections.rowser_access, /do-not-attach| · control/);
assert.equal((await call('tabs',{recent:true})).text, '[{"id":"sample"}]');
const shot = await call('screenshot',{tab:'sample'});
assert.equal(shot.type,'image');
assert.equal(shot.mimeType,'image/png');
await assert.rejects(call('new_tab',{url:'https://docs.new/'}),/declined/);
await assert.rejects(call('insert',{tab:'sample',target:'@abcd123456-1',text:'Testing 🦀'}),/declined/);
await assert.rejects(call('press',{tab:'sample',target:'@abcd123456-1',key:'Mod+B'}),/declined/);
await assert.rejects(call('fill',{tab:'sample',target:'@abcd123456-1',value:"a ' b"}),/declined/);
await assert.rejects(call('status'), /disconnected/);
