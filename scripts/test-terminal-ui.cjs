// Run from repo root with playwright-core on NODE_PATH and a matching Chromium,
// or point CHROMIUM at a local binary. No network, real shell, or Jira account.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { chromium } = require('playwright-core');

async function testPage(page) {
  const operation = fs.readFileSync('src/cef_app/terminal_page.js', 'utf8');
  const run = (action, prefix = 'abc1234567') => page.evaluate(
    `JSON.parse((${operation})(${JSON.stringify({url: page.url(), action, prefix})}))`);
  await page.setContent(`
    <style>body {margin:0} main {height:100vh;overflow:auto} button {display:block}
      [role=menu] {position:fixed;top:20px;left:150px;background:white}</style>
    <main>${'<button>Board card</button>'.repeat(200)}</main>
    <div role="menu" onclick="document.title=event.target.innerText">
      <div role="menuitem" tabindex="-1"><span>Won't Do</span></div>
      <div role="menuitemradio" aria-disabled="true">Duplicate</div>
      <div role="menuitemcheckbox">Flag</div>
      <div role="option" aria-labelledby="desc"></div><span id="desc">Done</span>
      <div style="cursor:pointer"><span>Review</span></div>
      <div hidden role="option">Not visible</div>
      <input type="password"><input type="file">
    </div>`);
  const {elements} = await run({kind:'snapshot'});
  assert.equal(elements.length, 120);
  const find = name => elements.find(e => e.label === name);
  assert.equal(find('Done').role, 'option');
  assert.equal(find('Flag').role, 'menuitemcheckbox');
  assert.ok(find('Review'));
  assert.ok(!find('Not visible') && !elements.some(e => e.tag === 'input'));
  const click = label => run({kind:'click', target:find(label).ref});
  assert.ok((await click('Duplicate')).error);
  assert.ok((await click("Won't Do")).ok);
  assert.equal(await page.title(), "Won't Do");
  await page.locator('[role=menuitem]').evaluate(el => el.innerText = 'Different action');
  assert.ok((await click("Won't Do")).error);
  await run({kind:'snapshot'}, 'def1234567');
  assert.ok((await click('Flag')).error);
  const scroll = await run({kind:'scroll',pixels:200});
  assert.equal(scroll.y, 200);
  assert.equal(scroll.nested, true);
}

async function testEditor(page) {
  const operation = fs.readFileSync('src/cef_app/terminal_page.js', 'utf8');
  const run = action => page.evaluate(`JSON.parse((${operation})(${JSON.stringify({url:page.url(), action, prefix:'abcd123456'})}))`);
  const input = await page.context().newCDPSession(page);
  await page.setContent(`<iframe id="outer"></iframe>
    <iframe sandbox srcdoc="<button>Private frame</button>"></iframe>
    <input type="password"><input type="file">`);
  await page.evaluate(() => {
    const outer = document.querySelector('#outer').contentDocument;
    outer.body.innerHTML = '<input aria-label="Title"><iframe></iframe>';
    const inner = outer.querySelector('iframe').contentDocument;
    inner.body.innerHTML = '<button onclick="this.innerText=\'Clicked\'">Click me</button><div contenteditable="true" aria-label="Notes">Start</div>';
    const editor = inner.querySelector('div');
    editor.addEventListener('keydown', e => { if (e.ctrlKey && e.key === 'b') editor.dataset.bold = 'yes'; });
  });
  const {elements} = await run({kind:'snapshot'});
  const ref = name => elements.find(e => e.label === name).ref;
  assert.equal(elements.length,3);
  assert.equal(elements.find(e => e.label === 'Notes').frame, '/1/1');
  assert.ok((await run({kind:'fill',target:ref('Title'),value:'Example'})).ok);
  const outer = page.frameLocator('#outer');
  assert.equal(await outer.locator('input').inputValue(),'Example');
  assert.ok((await run({kind:'click',target:ref('Click me')})).ok);
  assert.match((await run({kind:'read'})).text, /Clicked/);
  const focus = {kind:'focus',target:ref('Notes'),editable:true};
  assert.ok((await run(focus)).focused);
  await input.send('Input.insertText',{text:'Hello 🦀'});
  const editor = outer.frameLocator('iframe').locator('div');
  assert.match(await editor.innerText(),/Hello 🦀/);
  for (const type of ['rawKeyDown','keyUp']) await input.send('Input.dispatchKeyEvent',
    {type, key:'b',code:'KeyB',windowsVirtualKeyCode:66,modifiers:2});
  assert.equal(await editor.getAttribute('data-bold'),'yes');
  await editor.evaluate(el => el.ownerDocument.getSelection().selectAllChildren(el));
  const selection = await run({kind:'selection'});
  assert.match(selection.selection,/Hello 🦀/);
  assert.equal(selection.text,undefined);
  await page.locator('#outer').evaluate(el => el.remove());
  assert.ok((await run(focus)).error);
  // Local fixture only. No requests go to Google.
  await page.route('https://docs.google.com/document/d/fixture/edit', route => route.fulfill({
    contentType:'text/html', body:`<iframe class="docs-texteventtarget-iframe" aria-hidden="true" style="opacity:0"></iframe>
      <script>document.querySelector('iframe').contentDocument.body.contentEditable='true'</script>`}));
  await page.goto('https://docs.google.com/document/d/fixture/edit');
  const proxy = (await run({kind:'snapshot'})).elements.find(e => e.label === 'Google Docs text editor');
  assert.ok(proxy?.editable);
  assert.ok((await run({...focus,target:proxy.ref})).focused);
  await input.send('Input.insertText',{text:'Sample'});
  assert.equal(await page.frameLocator('iframe').locator('body').innerText(),'Sample');
  // Real Google Docs also nests a contenteditable div inside the proxy iframe body.
  await page.route('https://docs.google.com/document/d/nested/edit', route => route.fulfill({
    contentType:'text/html', body:`<iframe class="docs-texteventtarget-iframe" aria-hidden="true" style="opacity:0"></iframe>
      <script>document.querySelector('iframe').contentDocument.body.innerHTML='<div contenteditable="true" role="textbox"></div>'</script>`}));
  await page.goto('https://docs.google.com/document/d/nested/edit');
  const nestedProxy = (await run({kind:'snapshot'})).elements.find(e => e.label === 'Google Docs text editor');
  assert.ok(nestedProxy?.editable);
  assert.ok((await run({...focus,target:nestedProxy.ref})).focused);
  await input.send('Input.insertText',{text:'Nested'});
  assert.equal(await page.frameLocator('iframe').locator('[contenteditable]').innerText(),'Nested');
  await input.detach();
}

async function testSidebar(page) {
  await page.goto('http://fixture/sidebar.html');
  await page.evaluate(() => window.__rowserSync({
    tabs: [
      {id:'pin', url:'https://example.org', pinned:true, order:0},
      {id:'shell', title:'Terminal', url:'rowser://terminal/', terminal_cwd:'/tmp', permanent:true, pinned:true, order:5},
      {id:'gh', title:'GitHub PRs', url:'rowser://github', permanent:true, pinned:true, order:1}
    ],
    runtime: {
      shell: { loaded: true, is_loading: false, can_go_back: false, can_go_forward: false, agent_connected: true }
    },
    active_tab_id:'shell', github:{
      status:'ready', my_pr_count:6,
      ready_to_merge_count:1, reviewed_count:2, unreviewed_count:2, draft_count:1
    }
  }));
  assert.equal(await page.locator('[data-tab-id="shell"] .agent-connected-led').count(), 1);
  const ghChips = await page.locator('[data-tab-id="gh"] .gh-chip').allTextContents();
  assert.deepEqual(ghChips, ['✓ 1 ready', '2 reviewed', '2 no review', '1 draft']);
  const cards = await page.locator('.pinned-card').evaluateAll(nodes => nodes.map(n => [n.dataset.tabId, n.offsetWidth]));
  assert.deepEqual(cards.map(c => c[0]), ['gh', 'shell', 'pin']);
  assert.ok(cards[0][1] === cards[1][1] && cards[1][1] > cards[2][1]);
  const pin = page.locator('[data-tab-id="shell"]');
  assert.equal(await pin.innerText(), 'Terminal\nCtrl+2');
  await pin.click();
  assert.deepEqual(await page.evaluate(() => window.sent.at(-1)), {type:'activate_tab',tab_id:'shell'});
  await pin.click({button:'right'});
  assert.equal(await page.locator('[data-ctx="gh-refresh"], [data-ctx="tab-close"]').count(), 0);
  await page.click('[data-ctx="new-pi"]');
  assert.equal(await page.evaluate(() => window.sent.at(-1).agent), 'pi');
  await pin.click({button:'right'});
  await page.click('[data-ctx="new-omp"]');
  assert.equal(await page.evaluate(() => window.sent.at(-1).agent), 'omp');
  await page.click('#btn-new-omp');
  assert.deepEqual(await page.evaluate(() => window.sent.at(-1)), {type:'create_terminal', folder_id:null, agent:'omp'});
  await page.click('#btn-new-terminal');
  assert.equal(await page.evaluate(() => window.sent.at(-1).agent), null);
  // Every deck button stays on screen without clipping its label, down to the narrow layout.
  for (const width of [420, 300, 240]) {
    await page.setViewportSize({width, height:800});
    const clipped = await page.locator('.deck-controls .deck-btn').evaluateAll(buttons =>
      buttons.filter(b => b.scrollWidth > b.clientWidth + 1 || b.getBoundingClientRect().right > innerWidth).map(b => b.id));
    assert.deepEqual(clipped, [], `width ${width}`);
  }
  await page.setViewportSize({width:840, height:800});
}

async function testTerminalLinks(page) {
  await page.goto('http://fixture/terminal.html');
  const {cols, rows} = await page.evaluate(() => window.sent.findLast(m => m.type === 'open' || m.type === 'resize'));
  const box = await page.locator('.xterm-screen').boundingBox();
  const point = (col, row) => [box.x + (col + 0.5) * box.width / cols, box.y + (row + 0.5) * box.height / rows];
  const wrapped = `https://example.org/${'a'.repeat(cols)}?q=1&x=2#part`;
  const local = 'http://localhost:8080/docs';
  const label = (url, text) => `\x1b]8;;${url}\x07${text}\x1b]8;;\x07`;
  const output = [`(${wrapped}).`, label(local, 'Click here'), label('file:///tmp/no.html', 'Not a web link'),
    'https://user@example.org/', 'Plain text'].join('\r\n');
  await page.evaluate(output => window.terminalEvent({output}), Buffer.from(output).toString('base64'));
  await page.waitForFunction(() => window.sent.some(m => m.type === 'ack'));
  const opened = () => page.evaluate(() => window.sent.filter(m => m.type === 'open_link').map(m => m.url));
  assert.deepEqual(await opened(), []);
  await page.mouse.move(...point(3, 1));
  assert.equal(await page.locator('#linkPreview').textContent(), wrapped);
  await page.mouse.down();
  await page.mouse.move(...point(10, 1), {steps: 5});
  await page.mouse.up();
  await page.mouse.click(...point(2, 2), {button:'right'});
  for (const row of [3, 4, 5]) await page.mouse.click(...point(3, row));
  assert.deepEqual(await opened(), []);
  await page.mouse.click(...point(3, 1));
  await page.mouse.move(...point(2, 2));
  assert.equal(await page.locator('#linkPreview').textContent(), local);
  await page.mouse.click(...point(2, 2));
  assert.deepEqual(await opened(), [wrapped, local]);

  // Mouse-tracking programs should get ordinary clicks but not clicks on links.
  await page.evaluate(output => {
    window.terminalEvent({scope:'off',ready:true,label:'Off'});
    window.sent = [];
    window.terminalEvent({output});
  }, Buffer.from('\x1b[?1000h\x1b[?1006h').toString('base64'));
  await page.waitForFunction(() => window.sent.some(m => m.type === 'ack'));
  await page.mouse.click(...point(3, 1));
  assert.deepEqual(await opened(), [wrapped]);
  const inputs = () => page.evaluate(() => window.sent.filter(m => m.type === 'input').length);
  assert.equal(await inputs(), 0);
  await page.mouse.click(...point(3, 5));
  assert.ok(await inputs() > 0);

  // Alternate-screen TUIs scroll one line per report, so send one per line scrolled.
  const wheel = async (lines, setup) => {
    await page.evaluate(output => { window.sent = []; window.terminalEvent({output}); }, Buffer.from(setup).toString('base64'));
    await page.waitForFunction(() => window.sent.some(m => m.type === 'ack'));
    await page.mouse.move(...point(4, 2));
    await page.mouse.wheel(0, (lines + Math.sign(lines) / 2) * box.height / rows);
    return page.evaluate(() => window.sent.filter(m => m.type === 'input').map(m => m.data).join(''));
  };
  assert.equal(await wheel(3, '\x1b[?1006h'), '\x1b[<65;5;3M'.repeat(3));
  assert.equal(await wheel(-2, '\x1b[?1000l\x1b[?1049h'), '\x1b[A'.repeat(2));
  assert.equal(await wheel(4, '\x1b[?1h'), '\x1bOB'.repeat(4));
  assert.equal(page.url(), 'http://fixture/terminal.html');
}

async function testPluginGreenLight(page) {
  await page.goto('http://fixture/terminal.html');
  // Direct Pi session waiting for plugin handshake shows pulsing linking state with minimal label.
  await page.evaluate(() => window.terminalEvent({
    scope:'workspace', label:'All web tabs', ready:true, cwd:'/tmp',
    screenshots:true, control:true, autoApprove:false, defaultAutoApprove:false,
    launchedAgent:'Pi', pluginConnected:false, shellSeen:false, piSeen:false, paired:false
  }));
  assert.equal(await page.locator('#agentLabel').textContent(), 'Pi');
  assert.equal(await page.locator('#agents').evaluate(e => e.classList.contains('linked')), true);
  assert.equal(await page.locator('#agents').evaluate(e => e.classList.contains('connected')), false);

  // Once the Rowser plugin contacts the bridge, the solid green light turns on and hover shows details.
  await page.evaluate(() => window.terminalEvent({
    scope:'workspace', label:'All web tabs', ready:true, cwd:'/tmp',
    screenshots:true, control:true, autoApprove:false, defaultAutoApprove:false,
    launchedAgent:'Pi', pluginConnected:true, shellSeen:true, piSeen:false, paired:false, command:'status'
  }));
  assert.equal(await page.locator('#agentLabel').textContent(), 'Pi');
  assert.equal(await page.locator('#agents').evaluate(e => e.classList.contains('connected')), true);
  assert.equal(await page.locator('#agentLed').evaluate(e => getComputedStyle(e).backgroundColor), 'rgb(34, 229, 132)');
  assert.match(await page.locator('#agentTip').textContent(), /Connected · Pi/);
  assert.match(await page.locator('#agentTip').textContent(), /All web tabs · read · screenshots · control/);

  // Auto-linked Herdr workspaces show minimal "Herdr" label with all workspaces in hover tooltip.
  await page.evaluate(() => window.terminalEvent({
    scope:'workspace', label:'All web tabs', ready:true, cwd:'/tmp',
    screenshots:true, control:true, autoApprove:true, defaultAutoApprove:true,
    herdr:'w9', herdrWorkspaces:['w1', 'w9'], paired:true, piSeen:true, pluginConnected:true
  }));
  assert.equal(await page.locator('#agentLabel').textContent(), 'Herdr');
  assert.equal(await page.locator('#agents').evaluate(e => e.classList.contains('connected')), true);
  assert.match(await page.locator('#agentTip').textContent(), /Connected · Herdr \(w1, w9\)/);

  // When paused / sharing off, light switches from green to paused amber with minimal "Paused" label.
  await page.evaluate(() => window.terminalEvent({
    scope:'off', label:'Off', ready:true, cwd:'/tmp',
    screenshots:false, control:false, autoApprove:false, defaultAutoApprove:false,
    herdr:'w9', herdrWorkspaces:['w9'], paired:true, piSeen:false, pluginConnected:false
  }));
  assert.equal(await page.locator('#agentLabel').textContent(), 'Paused');
  assert.equal(await page.locator('#agents').evaluate(e => e.classList.contains('paused')), true);
  assert.equal(await page.locator('#agents').evaluate(e => e.classList.contains('connected')), false);
}

async function testTheme(page) {
  await page.goto('http://fixture/terminal.html');
  const colors = await page.evaluate(async () => {
    const background = () => getComputedStyle(document.querySelector('.xterm-scrollable-element')).backgroundColor;
    const results = [];
    for (const skin of ['neon-deck','arasaka-gold','ghost-shell','winamp-2099','frosted-glass']) {
      window.terminalEvent({scope:'off',skin,ready:true,label:'Off'});
      window.terminalEvent({appearance:{fontSize:13, cursorStyle:'bar'}});
      await new Promise(resolve => requestAnimationFrame(resolve));
      results.push([getComputedStyle(document.body).backgroundColor,background()]);
    }
    return results;
  });
  assert.equal(new Set(colors.map(([body]) => body)).size, 5);
  for (const [body, terminal] of colors) assert.equal(terminal, body);
}

(async () => {
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM});
  try {
    const page = await browser.newPage({viewport:{width:840,height:800}});
    page.setDefaultTimeout(3500);
    const errors = [];
    page.on('pageerror', e => errors.push(e.message));
    await page.addInitScript(() => {
      window.sent = [];
      window.__rowserSend = raw => window.sent.push(JSON.parse(raw));
    });
    await page.route('**/*', route => {
      const name = route.request().url().split('/').at(-1);
      if (name === 'sidebar.html') return route.fulfill({contentType:'text/html',
        body:fs.readFileSync('src/ui/sidebar.html','utf8').replace('rowser://ui/skin.css','skin.css')});
      if (['terminal.html','terminal.js','skin.css'].includes(name)) return route.fulfill({path:`src/ui/${name}`});
      if (['xterm.js','addon-fit.js','addon-web-links.js','xterm.css'].includes(name)) return route.fulfill({path:`src/ui/vendor/${name}`});
      return route.abort();
    });
    for (const test of [testPage, testEditor, testSidebar, testTerminalLinks, testPluginGreenLight, testTheme]) {
      await test(page);
      assert.deepEqual(errors, []);
      console.log(`${test.name}: ok`);
    }
  } finally { await browser.close(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
