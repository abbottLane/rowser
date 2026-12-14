(() => {
  'use strict';
  const el = id => document.getElementById(id);
  const fallbackFonts = '"MesloLGS Nerd Font Mono", "MesloLGS NF", "JetBrainsMono Nerd Font Mono", Menlo, "DejaVu Sans Mono", monospace';
  const term = new Terminal({
    fontFamily: fallbackFonts, fontSize: 14,
    cursorBlink: true, scrollback: 10000, macOptionIsMeta: true,
    theme: { background: '#0b0f16', foreground: '#d9e2ef', cursor: '#6fddf3', selectionBackground: '#355476' }
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open(el('screen'));
  let connected = false;
  let lastPage, lastUrl;
  const send = cmd => window.__rowserSend(JSON.stringify(cmd));
  const open = () => {
    fit.fit();
    term.focus();
    send({type: 'open', cols: term.cols, rows: term.rows});
  };
  term.onResize(({cols, rows}) => send({type: 'resize', cols, rows}));
  term.onData(data => { if (connected) send({type: 'input', data}); });
  new ResizeObserver(() => fit.fit()).observe(el('screen'));
  window.addEventListener('focus', () => { if (!el('options').matches(':popover-open')) term.focus(); });
  for (const scope of ['page', 'folder', 'workspace', 'revoke']) {
    el(scope).onclick = event => {
      if (!event.isTrusted || !connected) return;
      send({type: 'share', scope, page: lastPage, url: lastUrl});
      el('options').hidePopover();
      term.focus();
    };
  }
  el('restart').onclick = () => {
    el('restart').hidden = true;
    term.reset();
    open();
  };
  window.terminalEvent = msg => {
    if (msg.appearance) {
      const options = msg.appearance;
      // Ghostty bundles JetBrains Mono. Use an installed Nerd Font when the
      // bundled font isn't available to Chromium, including Powerline glyphs.
      const family = options.fontFamily || 'JetBrains Mono';
      term.options = { ...options, fontFamily: `${CSS.escape(family)}, ${fallbackFonts}` };
      document.body.style.backgroundColor = options.theme.background;
      fit.fit();
      term.refresh(0, term.rows - 1);
    } else if (msg.output) {
      const bytes = Uint8Array.from(atob(msg.output), c => c.charCodeAt(0));
      term.write(bytes, () => send({type: 'ack'}));
    } else if (msg.exit) {
      connected = false;
      el('options').hidePopover();
      el('state').textContent = msg.exit;
      el('access').hidden = el('revoke').hidden = true;
      el('restart').hidden = false;
    } else if (msg.warning) {
      el('state').textContent = msg.warning;
    } else if (msg.scope) {
      connected = true;
      lastPage = msg.page;
      lastUrl = msg.url;
      el('state').textContent = '';
      el('cwd').textContent = el('cwd').title = msg.cwd;
      el('access').hidden = el('access').disabled = false;
      el('access').textContent = (msg.scope === 'off' ? 'Browser access: ' : 'Sharing: ') + msg.label + ' ▾';
      el('access').classList.toggle('shared', msg.scope !== 'off');
      el('revoke').hidden = msg.scope === 'off';
      el('page').hidden = !lastPage;
      el('page').querySelector('bdi').textContent = msg.title;
      el('page').querySelector('small').textContent = msg.url;
      el('folder').textContent = msg.folder ? 'This folder · direct tabs only' : 'All unfiled web tabs';
    }
  };
  setTimeout(() => {
    if (!connected && el('restart').hidden) el('cwd').textContent = 'Use + Terminal in the sidebar to start a shell.';
  }, 3000);
  if (typeof window.__rowserSend === 'function') open();
})();
