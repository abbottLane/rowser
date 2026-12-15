// Run from the repo root with playwright-core on NODE_PATH and CHROMIUM set.
// Exercise the bundled dashboard without a GitHub account or network access.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { chromium } = require('playwright-core');

(async () => {
  const browser = await chromium.launch({executablePath: process.env.CHROMIUM});
  try {
    const page = await browser.newPage();
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.route('**/*', route => route.abort());
    await page.evaluate(() => {
      window.sent = [];
      window.__rowserSend = payload => window.sent.push(JSON.parse(payload));
    });
    await page.setContent(fs.readFileSync('src/ui/github.html', 'utf8'));
    const sync = review_prs => page.evaluate(review_prs => window.__rowserGithubSync({
      status:'ready', review_prs, my_prs:[]
    }), review_prs);
    const titles = id => page.locator(`#${id}-pr-list .pr-title`).allTextContents();
    const pr = (number, title, state, relation = 'reviewed', changed = false) => ({
      title, number, url:`https://github.com/org/repo/pull/${number}`, repo:'org/repo',
      author:'dev', updated_at:`2026-01-0${number}T00:00:00Z`, additions:2, deletions:1,
      my_review_state:state, review_relation:relation, review_head_changed:changed
    });
    const draft = pr(1, 'Unsubmitted', 'PENDING', 'review_requested');
    const approved = pr(2, 'Approved', 'APPROVED');
    assert.equal(await page.textContent('#started-count'), '…');
    await sync([
      pr(7, 'Commented', 'COMMENTED'), approved, pr(3, 'Pushed', 'APPROVED', 'reviewed', true),
      pr(4, 'Re-requested', 'CHANGES_REQUESTED', 're_requested'),
      pr(5, 'Untouched', null, 'review_requested'), draft, pr(6, 'Dismissed', 'DISMISSED')
    ]);
    assert.deepEqual(await titles('started'), ['Unsubmitted', 'Dismissed', 'Re-requested', 'Pushed', 'Commented']);
    assert.deepEqual(await titles('approved'), ['Approved']);
    assert.deepEqual(await titles('review'), ['Untouched']);
    assert.equal(await page.textContent('#stat-started'), '5');
    assert.equal(await page.textContent('#stat-req'), '1');
    assert.match(await page.textContent('#started-pr-list'), /FINISH REVIEW/);
    assert.match(await page.textContent('#started-pr-list'), /NEW COMMITS/);
    await page.click('[data-filter="attention"]');
    assert.equal(await page.textContent('#started-count'), '4 / 5');
    await page.fill('#filter-input', 'unsubmitted');
    assert.deepEqual(await titles('started'), ['Unsubmitted']);
    await page.locator('#started-pr-list article').press('Enter');
    assert.deepEqual(await page.evaluate(() => window.sent.at(-1)), {type:'create_tab', url:draft.url, activate:true});
    await page.fill('#filter-input', '');
    await page.click('[data-filter="all"]');
    await sync([{...draft, my_review_state:'APPROVED', review_relation:'reviewed'}]);
    assert.deepEqual(await titles('started'), []);
    assert.deepEqual(await titles('approved'), ['Unsubmitted']);
    await sync([]);
    assert.equal(await page.locator('article').count(), 0);
    assert.deepEqual(errors, []);
    console.log('GitHub review sections, filters, navigation and refresh: ok');
  } finally { await browser.close(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
