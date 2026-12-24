(() => {
  'use strict';
  const el = id => document.getElementById(id);
  const fallbackFonts = '"MesloLGS Nerd Font Mono", "MesloLGS NF", "JetBrainsMono Nerd Font Mono", Menlo, "DejaVu Sans Mono", monospace';
  // Herdr's terminal theme uses ANSI slots as well as the default foreground/background.
  function palette() {
    const css = getComputedStyle(document.documentElement);
    const color = name => css.getPropertyValue('--' + name).trim();
    const background = color('chassis-bg'), foreground = color('text-primary');
    return {
      background, foreground, cursor: color('neon-primary'), cursorAccent: background,
      selectionBackground: `rgba(${color('neon-primary-rgb')}, 0.28)`,
      black: '#080a10', red: '#ff617c', green: '#53dfa3', yellow: '#f4c363',
      blue: '#78aaff', magenta: '#d399ff', cyan: color('neon-primary'), white: color('text-secondary'),
      brightBlack: color('text-muted'), brightRed: '#ff8fa3', brightGreen: '#8afac5',
      brightYellow: '#ffe397', brightBlue: '#a2caff', brightMagenta: '#ebbdff',
      brightCyan: color('lcd-text'), brightWhite: foreground
    };
  }
  // OSC 8 hyperlinks can have arbitrary labels. Preview the actual destination
  // and use the same click path for those links and plain, possibly wrapped URLs.
  function webLink(text) {
    if (!/^https?:\/\//i.test(text) || /[\s\\\x00-\x1f\x7f]/.test(text) || !URL.canParse(text)) return '';
    const url = new URL(text);
    return url.username || url.password ? '' : url.href;
  }
  const preview = el('linkPreview');
  const links = {
    hover(_event, text) { preview.textContent = webLink(text); },
    leave() { preview.textContent = ''; },
    activate(event, text) {
      if (!event.isTrusted || event.button !== 0 || term.hasSelection()) return;
      const url = webLink(text);
      if (url) send({type: 'open_link', url});
    }
  };
  const term = new Terminal({
    linkHandler: links,
    fontFamily: fallbackFonts, fontSize: 14,
    cursorBlink: true, scrollback: 10000, macOptionIsMeta: true,
    theme: palette()
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.loadAddon(new WebLinksAddon.WebLinksAddon(links.activate, links));
  term.open(el('screen'));
  // Mouse-reporting TUIs (e.g. Herdr) would receive the click as well as
  // opening the link. Claim just the primary link gesture in that mode.
  let linkPress;
  el('screen').addEventListener('mousedown', event => {
    linkPress = null;
    if (event.button !== 0 || event.shiftKey || event.altKey || !event.isTrusted ||
        !preview.textContent || term.modes.mouseTrackingMode === 'none') return;
    event.preventDefault();
    event.stopPropagation();
    linkPress = {url: preview.textContent, x: event.clientX, y: event.clientY};
  }, true);
  el('screen').addEventListener('mouseup', event => {
    if (!linkPress || event.button !== 0) return;
    const {url, x, y} = linkPress;
    linkPress = null;
    event.stopPropagation();
    if (preview.textContent === url && Math.hypot(event.clientX - x, event.clientY - y) < 5) {
      links.activate(event, url);
    }
  }, true);
  let connected = false;
  let lastPage, lastUrl, promptKey, permissions, agentChoice;
  let connecting = false;
  el('options').addEventListener('beforetoggle', event => {
    agentChoice = null;
    connecting = event.newState === 'open' && event.source === el('agents') && !permissions?.paired && !permissions?.pluginConnected;
    if (event.newState !== 'open') return;
    el('options').classList.toggle('connecting', connecting);
    el('accessTitle').textContent = connecting ? 'Connect agents · Local Herdr (default)' : 'Browser access';
    el('agentInfo').hidden = el('shareLabel').hidden = !connecting;
    el('pi').hidden = el('scopes').hidden = connecting;
    if (connecting) {
      el('agentNote').classList.remove('error');
      el('workspaceName').textContent = 'Looking for the focused workspace…';
      el('agentNote').textContent = '';
      send({type: 'discover'});
    }
    el('screenshots').checked = !!permissions?.screenshots;
    const autoDefault = permissions?.scope === 'off' ? !!permissions?.defaultAutoApprove : !!permissions?.autoApprove;
    el('autoApprove').checked = autoDefault;
    el('control').checked = !!permissions?.control || autoDefault;
  });
  el('autoApprove').addEventListener('change', () => {
    if (el('autoApprove').checked) el('control').checked = true;
  });
  el('control').addEventListener('change', () => {
    if (!el('control').checked) el('autoApprove').checked = false;
  });
  const send = cmd => window.__rowserSend(JSON.stringify(cmd));
  const open = () => {
    fit.fit();
    term.focus();
    send({type: 'open', cols: term.cols, rows: term.rows});
  };
  term.onResize(({cols, rows}) => send({type: 'resize', cols, rows}));
  term.onData(data => { if (connected) send({type: 'input', data}); });
  // xterm.js sends one report (or arrow key) per wheel event however far it
  // scrolled, and damps small trackpad deltas to 30%. Alternate-screen TUIs
  // such as Pi scroll one line per report on macOS, so send one per line like
  // native terminals, at the same pixel rate as scrollback scrolling.
  let sgrMouse = false, wheelCarry = 0;
  term.parser.registerCsiHandler({prefix: '?', final: 'h'}, params => {
    if (params.includes(1006)) sgrMouse = true;
    return false;
  });
  term.parser.registerCsiHandler({prefix: '?', final: 'l'}, params => {
    if (params.includes(1006) || params.includes(1016)) sgrMouse = false;
    return false;
  });
  term.parser.registerEscHandler({final: 'c'}, () => { sgrMouse = false; return false; });
  const screen = term.element.querySelector('.xterm-screen');
  term.attachCustomWheelEventHandler(event => {
    const mode = term.modes.mouseTrackingMode;
    const reporting = mode !== 'none' && mode !== 'x10';
    if (event.shiftKey || !event.deltaY || !(reporting ? sgrMouse : term.buffer.active.type === 'alternate')) return true;
    event.preventDefault();
    const rect = screen.getBoundingClientRect();
    const lines = event.deltaMode === WheelEvent.DOM_DELTA_LINE ? event.deltaY :
      event.deltaMode === WheelEvent.DOM_DELTA_PAGE ? event.deltaY * term.rows :
      event.deltaY * term.rows / rect.height;
    if (Math.sign(lines) !== Math.sign(wheelCarry)) wheelCarry = 0;
    wheelCarry += lines * term.options.scrollSensitivity;
    const count = Math.trunc(Math.abs(wheelCarry));
    if (!count || !connected) return false;
    wheelCarry %= 1;
    let report;
    if (reporting) {
      const clamp = (value, max) => Math.min(max, Math.max(1, value));
      const col = clamp(Math.floor((event.clientX - rect.left) * term.cols / rect.width) + 1, term.cols);
      const row = clamp(Math.floor((event.clientY - rect.top) * term.rows / rect.height) + 1, term.rows);
      const button = (event.deltaY < 0 ? 64 : 65) | (event.altKey ? 8 : 0) | (event.ctrlKey ? 16 : 0);
      report = `\x1b[<${button};${col};${row}M`;
    } else {
      report = (term.modes.applicationCursorKeysMode ? '\x1bO' : '\x1b[') + (event.deltaY < 0 ? 'A' : 'B');
    }
    send({type: 'input', data: report.repeat(count)});
    return false;
  });
  new ResizeObserver(() => fit.fit()).observe(el('screen'));
  window.addEventListener('focus', () => { if (!el('options').matches(':popover-open')) term.focus(); });
  for (const scope of ['page', 'folder', 'workspace', 'pause', 'revoke']) {
    el(scope).onclick = event => {
      if (!event.isTrusted || !connected) return;
      const connect = connecting && scope !== 'revoke';
      if (connect && !agentChoice) return;
      send({type: 'share', scope, page: lastPage, url: lastUrl, agent: connect ? agentChoice : null,
        access: {screenshots: el('screenshots').checked, control: el('control').checked, auto_approve: el('autoApprove').checked}});
      if (connect) {
        agentChoice = null;
        el('scopes').hidden = true;
        el('agentNote').textContent = 'Connecting…';
        return;
      }
      el('options').hidePopover();
      term.focus();
    };
  }
  for (const type of ['invite', 'herdr', 'unpair']) {
    el(type).onclick = event => {
      if (connected && event.isTrusted) send(type === 'herdr' ? {type: 'invite', herdr: true} : {type});
    };
  }
  el('pin').onclick = () => el('pin').select();
  for (const choice of ['allow', 'deny']) {
    el(choice).onclick = event => {
      if (!event.isTrusted || !connected || !promptKey) return;
      send({type: 'decide', key: promptKey, allow: choice === 'allow'});
      promptKey = null;
      el('approval').hidden = true;
      term.focus();
    };
  }
  el('restart').onclick = () => {
    el('restart').hidden = true;
    term.reset();
    sgrMouse = false;
    open();
  };
  window.terminalEvent = msg => {
    if (msg.agentTarget || msg.agentError) {
      if (!connecting) return;
      const target = msg.agentTarget;
      agentChoice = target?.choice;
      el('scopes').hidden = !target;
      el('agentNote').classList.toggle('error', !target);
      el('workspaceName').textContent = target ? `${target.label || 'Workspace'} · ${target.id}` : 'Not connected';
      el('agentNote').textContent = msg.agentError ||
        'Share with all current and future Pi and omp panes in this workspace until disconnected. Replaces its previous link.' +
        (target.install ? ' This installs the Rowser extension for Pi (and omp, if set up). Start a new agent pane for first use.' : ' Send a prompt in Pi or omp to use the link.');
    } else if (msg.appearance) {
      const options = msg.appearance;
      // Ghostty bundles JetBrains Mono. Use an installed Nerd Font when the
      // bundled font isn't available to Chromium, including Powerline glyphs.
      const family = options.fontFamily || 'JetBrains Mono';
      term.options = { ...options, fontFamily: `${CSS.escape(family)}, ${fallbackFonts}` };
      fit.fit();
      term.refresh(0, term.rows - 1);
    } else if (msg.output) {
      const bytes = Uint8Array.fromBase64(msg.output);
      term.write(bytes, () => send({type: 'ack'}));
    } else if (msg.exit) {
      connected = false;
      el('approval').hidden = true;
      el('options').hidePopover();
      el('state').textContent = msg.exit;
      el('agents').hidden = el('access').hidden = el('revoke').hidden = true;
      el('restart').hidden = false;
    } else if (msg.warning) {
      el('state').textContent = msg.warning;
    } else if (msg.scope) {
      const root = document.documentElement;
      if (msg.skin && root.dataset.skin !== msg.skin) {
        root.dataset.skin = msg.skin;
        term.options.theme = palette();
      }
      connected = true;
      lastPage = msg.page;
      lastUrl = msg.url;
      permissions = msg;
      el('herdr').hidden = el('invite').hidden = msg.scope === 'off' || msg.paired || !!msg.invite;
      el('pause').hidden = !msg.herdr || msg.scope === 'off';
      el('unpair').hidden = !msg.paired && !msg.invite;
      el('unpair').textContent = msg.herdr ? 'Disconnect Herdr workspace' : msg.paired ? 'Disconnect agent' : 'Cancel pairing';
      el('pin').hidden = !msg.invite;
      el('pin').value = msg.invite || '';
      el('pairNote').textContent = msg.herdr ? `Herdr ${msg.herdr} linked. Each time you share, all Pi and omp panes in that workspace have access. Stop sharing also disconnects the workspace.` :
        msg.paired ? 'Paired for up to 24 hours. Sharing this terminal also shares with the paired agent process, including after a restart.' :
        msg.invite?.startsWith('herdr-') ? 'Run /rowser pair in one Pi or omp pane in Herdr. Paste this code into the dialog within 2 minutes, never into chat. This links the whole workspace across Rowser restarts.' :
        msg.invite ? 'Copy this code into the /rowser pair dialog in Pi or omp within 2 minutes. Never send it in chat.' :
        msg.scope === 'off' ? 'Choose a scope first, then reopen this menu to pair a persistent pane.' :
        'Choose which Pi or omp agents should follow this terminal’s sharing permissions.';
      promptKey = msg.prompt?.key;
      el('approval').hidden = !promptKey;
      el('target').textContent = msg.prompt?.url || '';
      el('description').textContent = msg.prompt?.description || '';
      el('state').textContent = !msg.ready ? 'Bridge unavailable · start a fresh terminal' :
        msg.command && msg.command !== 'status' ? `Last request: ${msg.command}` :
        msg.pluginConnected ? 'Rowser plugin connected' :
        msg.scope === 'off' ? '' :
        msg.launchedAgent ? `Starting ${msg.launchedAgent} plugin…` :
        'Ready · run pi, omp, or rowser status';
      el('cwd').textContent = el('cwd').title = msg.cwd;
      if (connecting && msg.paired) {
        el('options').hidePopover();
        term.focus();
      }
      el('agents').hidden = !!msg.invite;
      el('agents').disabled = !msg.ready;
      const activeShare = msg.scope !== 'off';
      const pluginConnected = !!msg.pluginConnected;
      const hasHerdr = !!msg.herdr;
      const hasPaired = !!msg.paired;
      const agentName = msg.launchedAgent || null;
      let statusClass = '';
      let badgeText = 'Connect agents';
      let badgeTitle = 'Share browser tabs with Pi or omp in a local Herdr workspace';
      const permSummary = `${msg.label} · read${msg.screenshots ? ' · screenshots' : ''}${msg.control ? ' · control' : ''}${msg.autoApprove ? ' · auto-approve' : ''}`;
      if (pluginConnected) {
        statusClass = 'connected';
        const who = hasHerdr ? `Herdr ${msg.herdr}` : hasPaired ? 'Agent' : (agentName || 'Rowser plugin');
        badgeText = `${who} · connected`;
        badgeTitle = `Connected to the Rowser plugin · ${permSummary}`;
      } else if (activeShare && (hasPaired || agentName)) {
        statusClass = 'linked';
        badgeText = hasHerdr ? `Herdr ${msg.herdr} · ready` : hasPaired ? 'Agent · linked' : `${agentName} · connecting`;
        badgeTitle = `Waiting for the Rowser plugin to connect · ${permSummary}`;
      } else if (!activeShare && hasPaired) {
        statusClass = 'paused';
        badgeText = `${hasHerdr ? `Herdr ${msg.herdr}` : 'Agent'} · paused`;
        badgeTitle = 'Choose a scope to resume sharing';
      }
      el('agents').classList.toggle('connected', statusClass === 'connected');
      el('agents').classList.toggle('linked', statusClass === 'linked');
      el('agents').classList.toggle('paused', statusClass === 'paused');
      el('agentLabel').textContent = badgeText;
      el('agents').title = badgeTitle;
      el('access').hidden = el('access').disabled = false;
      el('access').textContent = (msg.scope === 'off' ? 'Browser access: ' : 'Sharing: ') + msg.label +
        (msg.screenshots ? ' · screenshots' : '') + (msg.control ? ' · control' : '') + (msg.autoApprove ? ' · auto-approve' : '') + ' ▾';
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
