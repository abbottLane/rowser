// Main document and accessible same-origin frames. The caller supplies data, never code.
(request => {
  const reply = result => JSON.stringify({url: location.href, ...result});
  if (request.url !== location.href) return reply({error: 'Page changed. Take a fresh snapshot.'});
  const choices = '[role=menuitem],[role=menuitemradio],[role=menuitemcheckbox],[role=option]';
  const menuRoot = '[role=menu],[role=listbox],:popover-open,[data-popper-placement],[data-placement]';
  const popup = `${menuRoot},[role=dialog],[role=alertdialog],dialog[open]`;
  const controls = `${choices},a[href],button,input,textarea,select,summary,[role=button],[role=link],
    [role=tab],[role=treeitem],[role=checkbox],[role=radio],[role=switch],[role=combobox],
    [role=textbox],[contenteditable]:not([contenteditable=false]),[onclick],[tabindex],[aria-haspopup],[aria-expanded]`;
  const visible = el => el.isConnected && el.getClientRects().length &&
    !el.closest('[inert],[aria-hidden=true]') && !el.matches('input[type=password],input[type=file]') &&
    el.checkVisibility({opacityProperty: true, visibilityProperty: true});
  const disabled = el => el.matches(':disabled') || !!el.closest('[aria-disabled=true]');
  const editable = el => !el.readOnly && (el.isContentEditable ||
    el.matches('textarea,input:is([type=text],[type=search],[type=email],[type=url],[type=tel],:not([type]))'));
  const labelledBy = el => el.getAttribute('aria-labelledby')?.split(/\s+/)
    .map(id => el.ownerDocument.getElementById(id)?.innerText).filter(Boolean).join(' ');
  const label = el => (el.getAttribute('aria-label') || labelledBy(el) || el.labels?.[0]?.innerText ||
    el.getAttribute('placeholder') || el.getAttribute('title') ||
    (!el.isContentEditable && !el.matches('input,textarea,select') && el.innerText) ||
    (el.isContentEditable && 'Text editor') || '')
    .trim().replace(/\s+/g, ' ').slice(0, 120);
  const role = el => el.getAttribute('role') || el.type || (el.isContentEditable ? 'textbox' : el.localName);
  const inView = el => {
    const r = el.getBoundingClientRect(), win = el.ownerDocument.defaultView;
    return r.bottom > 0 && r.right > 0 && r.top < win.innerHeight && r.left < win.innerWidth;
  };
  // Never use a frame URL to fetch content. contentDocument is null across origins.
  // Docs uses a small text-event iframe as the input surface for its canvas editor.
  const docsFrame = frame => location.origin === 'https://docs.google.com' &&
    location.pathname.startsWith('/document/') && frame.matches('iframe.docs-texteventtarget-iframe');
  function documents() {
    const docs = [{doc:document, path:'', proxy:false}];
    for (const parent of docs) {
      let index = 0;
      for (const frame of parent.doc.querySelectorAll('iframe,frame')) {
        if (docs.length >= 24) return docs;
        index++;
        const proxy = docsFrame(frame);
        if (!proxy && !visible(frame)) continue;
        const doc = frame.contentDocument;
        if (doc?.body) docs.push({doc, path:`${parent.path}/${index}`, proxy});
      }
    }
    return docs;
  }
  function selected() {
    let doc = document;
    for (let i = 0; i < 24 && doc.activeElement?.matches('iframe,frame'); i++) {
      doc = doc.activeElement.contentDocument;
      if (!doc) return '';
    }
    return doc.activeElement?.matches('input,textarea') ? '' : String(doc.getSelection() || '').slice(0,16000);
  }
  function text(docs, limit) {
    let result = '';
    for (const {doc, path, proxy} of docs) {
      if (proxy) continue;
      if (path) result += `\n[Frame ${path}]\n`;
      result += (doc.body?.innerText || '').slice(0, Math.max(0, limit - result.length));
      if (result.length >= limit) break;
    }
    return result.slice(0, limit);
  }
  const queryDeep = (root, selector, depth = 0, out = []) => {
    if (!root || depth > 6 || out.length >= 2000) return out;
    for (const el of root.querySelectorAll(selector)) out.push(el);
    for (const host of root.querySelectorAll('*')) {
      if (host.shadowRoot) queryDeep(host.shadowRoot, selector, depth + 1, out);
      if (out.length >= 2000) break;
    }
    return out;
  };
  const proxyTargets = doc => {
    if (doc.body?.isContentEditable) return [doc.body];
    const el = doc.querySelector('[contenteditable]:not([contenteditable=false])');
    return el ? [el] : [];
  };
  function collect({doc, path, proxy}, groups) {
    const candidates = new Set(proxy ? proxyTargets(doc) : queryDeep(doc, controls));
    if (!proxy) {
      // Some delegated menus give only the item wrapper a pointer cursor.
      for (const menu of queryDeep(doc, popup)) {
        if (!visible(menu)) continue;
        for (const el of menu.querySelectorAll('li,div,span')) {
          if (el.matches(controls) || getComputedStyle(el).cursor !== 'pointer') continue;
          if (getComputedStyle(el.parentElement).cursor !== 'pointer' && !el.querySelector(controls)) candidates.add(el);
        }
      }
    }
    for (const el of candidates) {
      if (proxy ? !el.isContentEditable : !visible(el)) continue;
      if (typeof el.click !== 'function' || el.matches('iframe,frame')) continue;
      const choice = el.matches(choices) || !!el.closest(menuRoot);
      const overlay = choice || !!el.closest(popup);
      const group = proxy || (editable(el) && doc.activeElement === el) ? 0 :
        inView(el) ? (choice ? 1 : overlay || path ? 2 : 3) : (overlay ? 4 : 5);
      if (groups[group].length < 120) groups[group].push({el, path, proxy});
    }
  }
  try {
    const action = request.action;
    if (action.kind === 'selection') return reply({selection:selected()});
    if (action.kind === 'read') return reply({selection:selected(), text:text(documents(),64000)});
    if (action.kind === 'snapshot') {
      const docs = documents();
      const groups = [[], [], [], [], [], []];
      for (const frame of docs) collect(frame, groups);
      const elements = [];
      const refs = new Map();
      for (const {el,path,proxy} of groups.flat()) {
        const ref = `@${request.prefix}-${elements.length + 1}`;
        const name = proxy ? 'Google Docs text editor' : label(el);
        refs.set(ref, {node:new WeakRef(el), name, href:el.href, role:role(el), path, proxy,
          doc:new WeakRef(el.ownerDocument), url:el.ownerDocument.URL});
        const r = !proxy && !path ? el.getBoundingClientRect() : null;
        const rect = r && r.width > 0 && r.height > 0
          ? [Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height)]
          : undefined;
        elements.push({ref, tag:el.localName, role:role(el), label:name, disabled:disabled(el),
          frame:path || undefined, editable:editable(el) || undefined, box:rect});
        if (elements.length === 120) break;
      }
      window.__rowserTerminalElements = refs;
      return reply({elements, scroll: {x: scrollX, y: scrollY, height: innerHeight,
        width: innerWidth, total: document.documentElement.scrollHeight}, text:text(docs,16000)});
    }
    if (action.kind === 'scroll') {
      if (document.scrollingElement?.scrollHeight <= innerHeight) {
        let panel = document.elementFromPoint(innerWidth / 2, innerHeight / 2);
        for (; panel && panel !== document.scrollingElement; panel = panel.parentElement) {
          if (panel.scrollHeight <= panel.clientHeight || !['auto', 'scroll'].includes(getComputedStyle(panel).overflowY)) continue;
          panel.scrollBy({top: action.pixels, behavior: 'instant'});
          return reply({ok: true, y: panel.scrollTop, nested: true});
        }
      }
      window.scrollBy({top: action.pixels, behavior: 'instant'});
      return reply({ok: true, y: scrollY});
    }
    if (action.kind === 'check') {
      // Wait condition probe. Data only; the caller decides what to do with it.
      let text_found = null;
      if (typeof action.text === 'string') {
        text_found = text(documents(), 400000).toLowerCase().includes(action.text.toLowerCase());
      }
      let shown = null;
      if (typeof action.selector === 'string') {
        try {
          let els = [];
          for (const frame of documents()) els = els.concat(queryDeep(frame.doc, action.selector));
          shown = els.some(visible);
        } catch (_) { return reply({selector_error: true}); }
      }
      return reply({text_found, visible: shown});
    }
    if (action.kind === 'network') {
      const requests = performance.getEntriesByType('resource').slice(-200).map(e => ({
        url: e.name, type: e.initiatorType || undefined,
        status: e.responseStatus || undefined, ms: Math.round(e.duration),
        kb: Math.round((e.transferSize || 0) / 1024),
      }));
      return reply({requests});
    }
    if (action.kind === 'extract') {
      let els = [];
      try {
        for (const frame of documents()) els = els.concat(queryDeep(frame.doc, action.selector));
      } catch (_) { return reply({selector_error: true}); }
      const matches = els.slice(0, 50).map(el => {
        const attrs = {};
        for (const name of ['href', 'src', 'alt', 'title', 'id', 'role', 'type']) {
          const v = el.getAttribute?.(name);
          if (v) attrs[name] = v.slice(0, 500);
        }
        return {tag: el.localName, text: (el.innerText || '').trim().slice(0, 2000), attrs};
      });
      return reply({matches, count: els.length});
    }
    const entry = window.__rowserTerminalElements?.get(action.target);
    const el = entry?.node.deref();
    const doc = el?.ownerDocument;
    const valid = () => el && entry.doc.deref() === doc && doc.URL === entry.url &&
      documents().some(f => f.doc === doc && f.path === entry.path && f.proxy === entry.proxy) &&
      (entry.proxy ? action.kind === 'focus' && el.isContentEditable : visible(el) && entry.name === label(el)) &&
      !disabled(el) && entry.href === el.href && entry.role === role(el);
    if (!valid()) return reply({error: 'Missing, changed or disabled element. Take a fresh snapshot.'});
    if (action.kind === 'focus') {
      if (action.editable && !editable(el)) return reply({error:'Expected a writable editor'});
      for (let win = doc.defaultView; win && win !== window; win = win.parent) {
        win.frameElement?.focus?.({preventScroll:true});
      }
      el.focus({preventScroll:true});
      const root = el.getRootNode?.() || doc;
      if (!valid() || (doc.activeElement !== el && root.activeElement !== el)) return reply({error:'Could not focus this control'});
      for (let win = doc.defaultView; win !== window; win = win.parent) {
        if (win.parent.document.activeElement !== win.frameElement) return reply({error:'Frame focus changed'});
      }
      return reply({focused:true});
    } else if (action.kind === 'click') {
      if (!inView(el)) el.scrollIntoView({block: 'nearest', inline: 'nearest', behavior: 'instant'});
      el.click();
    } else if (action.kind === 'fill') {
      el.focus({preventScroll:true});
      if (el.isContentEditable) el.innerText = action.value;
      else {
        if (!editable(el) && !(el.matches('input[type=number]') && !el.readOnly)) return reply({error:'Expected an editable text field'});
        const win = doc.defaultView;
        const proto = el.localName === 'input' ? win.HTMLInputElement.prototype : win.HTMLTextAreaElement.prototype;
        Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, action.value);
      }
      el.dispatchEvent(new doc.defaultView.Event('input', {bubbles: true}));
      el.dispatchEvent(new doc.defaultView.Event('change', {bubbles: true}));
    } else return reply({error: 'Unsupported operation'});
    return reply({ok: true});
  } catch (_) { return reply({error: 'Page operation failed. Take a fresh snapshot.'}); }
})
