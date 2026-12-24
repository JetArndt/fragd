/*
 * FRAGD interface logic (vanilla JavaScript, no build step, no dependencies).
 *
 * The C++ host exposes a few promise-returning bridge functions:
 *   __hostCommand(json)       -> engine JSON reply
 *   __hostPoll()              -> JSON array of change notifications
 *   __hostChooseFiles()       -> array of {path,name,size} or {error}
 *   __hostChooseFolder()      -> {path} (empty when cancelled) or {error}
 *   __hostOpenFolder(path)    -> {ok} or {ok:false,error}
 *   __hostAppInfo()           -> {version,platform}
 *
 * The engine owns all state. The UI renders immutable snapshots and uses
 * notifications only as an invalidation hint to fetch a fresh snapshot.
 */
(function () {
  'use strict';

  const TERMINAL_STATES = new Set(['completed', 'declined', 'cancelled', 'failed']);
  const POLL_INTERVAL_MS = 90;

  const CARD_COLORS = [
    '#7b8a45', '#5c8db3', '#9c5f4f', '#7a5fa0', '#3f8f82', '#a8793f',
    '#9a5570', '#4f6fa8', '#5f8a5a', '#8a6a52', '#4d8a9c', '#8c5f8f'
  ];

  const CARD_FONTS = {
    inter: { label: 'Inter', stack: "'Inter Variable', 'Segoe UI', sans-serif" },
    segoe: { label: 'Segoe UI', stack: "'Segoe UI', 'Segoe UI Variable Text', sans-serif" },
    georgia: { label: 'Georgia', stack: "Georgia, 'Times New Roman', serif" },
    times: { label: 'Times New Roman', stack: "'Times New Roman', Times, serif" },
    verdana: { label: 'Verdana', stack: "Verdana, Geneva, sans-serif" },
    courier: { label: 'Courier New', stack: "'Courier New', Courier, monospace" },
    trebuchet: { label: 'Trebuchet MS', stack: "'Trebuchet MS', 'Segoe UI', sans-serif" },
    comic: { label: 'Comic Sans MS', stack: "'Comic Sans MS', 'Comic Sans', cursive" }
  };

  const els = {
    codeTitle: document.getElementById('code-title'),
    deviceCode: document.getElementById('device-code'),
    connectionNote: document.getElementById('connection-note'),
    recipientCode: document.getElementById('recipient-code'),
    chooseFiles: document.getElementById('choose-files'),
    sendBtn: document.getElementById('send-btn'),
    fileSummary: document.getElementById('file-summary'),
    copyCode: document.getElementById('copy-code'),
    sendError: document.getElementById('send-error'),
    selectedFiles: document.getElementById('selected-files'),
    transfersSection: document.getElementById('transfers-section'),
    transfersList: document.getElementById('transfers-list'),
    cards: document.getElementById('cards'),
    cardsEmpty: document.getElementById('cards-empty'),
    pcEditor: document.getElementById('pc-editor'),
    editorCode: document.getElementById('editor-code'),
    editorPreview: document.getElementById('editor-preview'),
    editorName: document.getElementById('editor-name'),
    editorSwatches: document.getElementById('editor-swatches'),
    editorRandomColor: document.getElementById('editor-random-color'),
    editorFonts: document.getElementById('editor-fonts'),
    editorRemove: document.getElementById('editor-remove'),
    editorCancel: document.getElementById('editor-cancel'),
    editorSave: document.getElementById('editor-save'),
    brandLink: document.getElementById('brand-link'),
    toast: document.getElementById('toast')
  };

  const state = {
    snapshot: null,
    selectedFiles: [],
    busy: new Set(),
    lastNoticeSeq: 0,
    refreshing: false,
    refreshQueued: false,
    polling: false,
    sending: false,
    recipientTouched: false,
    editing: null,
    toastTimer: null,
    copyTimer: null
  };

  // ---------------------------------------------------------------------
  // Formatting helpers
  // ---------------------------------------------------------------------

  function escapeHtml(value) {
    return String(value === null || value === undefined ? '' : value).replace(/[&<>"']/g, function (ch) {
      switch (ch) {
        case '&': return '&amp;';
        case '<': return '&lt;';
        case '>': return '&gt;';
        case '"': return '&quot;';
        default: return '&#39;';
      }
    });
  }

  function formatBytes(value) {
    const bytes = Number(value) || 0;
    if (bytes < 1024) {
      return bytes + ' B';
    }
    const units = ['KB', 'MB', 'GB', 'TB'];
    let amount = bytes / 1024;
    let unitIndex = 0;
    while (amount >= 1024 && unitIndex < units.length - 1) {
      amount /= 1024;
      unitIndex += 1;
    }
    const text = amount >= 10 ? amount.toFixed(1) : amount.toFixed(2);
    return text.replace(/\.0+$/, '').replace(/(\.\d*?)0+$/, '$1') + ' ' + units[unitIndex];
  }

  function fileCountLabel(files) {
    const count = Array.isArray(files) ? files.length : 0;
    return count + (count === 1 ? ' file' : ' files');
  }

  function routeLabel(route) {
    if (route === 'direct') {
      return 'Direct';
    }
    if (route === 'relay') {
      return 'Relay';
    }
    return '';
  }

  function normalizeCode(value) {
    return String(value || '').toLowerCase().replace(/[^a-z0-9]/g, '').slice(0, 6);
  }

  function isValidCode(code) {
    return /^[a-z0-9]{6}$/.test(code);
  }

  function sanitizeColor(value) {
    return /^#[0-9a-fA-F]{6}$/.test(String(value || '')) ? String(value).toLowerCase() : CARD_COLORS[0];
  }

  function fontKey(value) {
    return Object.prototype.hasOwnProperty.call(CARD_FONTS, value) ? value : 'inter';
  }

  function fontStack(value) {
    return CARD_FONTS[fontKey(value)].stack;
  }

  function platformInfo(platform) {
    switch (String(platform || '').toLowerCase()) {
      case 'windows':
        return {
          label: 'Windows',
          icon: '<svg class="os-icon" viewBox="0 0 16 16" aria-hidden="true">' +
            '<rect x="1" y="1" width="6.2" height="6.2" rx="0.8" fill="#52a8ff"/>' +
            '<rect x="8.8" y="1" width="6.2" height="6.2" rx="0.8" fill="#52a8ff"/>' +
            '<rect x="1" y="8.8" width="6.2" height="6.2" rx="0.8" fill="#52a8ff"/>' +
            '<rect x="8.8" y="8.8" width="6.2" height="6.2" rx="0.8" fill="#52a8ff"/></svg>'
        };
      case 'linux':
        return { label: 'Linux', icon: '<span class="os-emoji" aria-hidden="true">🐧</span>' };
      case 'macos':
        return { label: 'macOS', icon: '<span class="os-emoji" aria-hidden="true">💻</span>' };
      case 'android':
        return { label: 'Android', icon: '<span class="os-emoji" aria-hidden="true">🤖</span>' };
      case 'ios':
        return { label: 'iOS', icon: '<span class="os-emoji" aria-hidden="true">📱</span>' };
      default:
        return { label: 'PC', icon: '<span class="os-emoji" aria-hidden="true">💻</span>' };
    }
  }

  // ---------------------------------------------------------------------
  // Native host access
  // ---------------------------------------------------------------------

  // Desktop (C++ WebView) exposes window.__hostX; Android exposes a single
  // @JavascriptInterface object at window.__androidHost with lowerCamel methods.
  function hostHas(name) {
    if (typeof window['__host' + name] === 'function') {
      return true;
    }
    const android = window.__androidHost;
    if (android) {
      const method = name.charAt(0).toLowerCase() + name.slice(1);
      return typeof android[method] === 'function';
    }
    return false;
  }

  function hostCall(name, arg) {
    const desktop = window['__host' + name];
    if (typeof desktop === 'function') {
      return arguments.length > 1 ? desktop(arg) : desktop();
    }
    const android = window.__androidHost;
    if (android) {
      const method = name.charAt(0).toLowerCase() + name.slice(1);
      if (typeof android[method] === 'function') {
        return arguments.length > 1 ? android[method](String(arg)) : android[method]();
      }
    }
    return null;
  }

  function hostAvailable() {
    return hostHas('Command') && hostHas('Poll');
  }

  // Some WebView bindings return JavaScript values, while older wrappers return
  // JSON strings. Accept both so the interface does not depend on that detail.
  function parseNative(value) {
    if (typeof value !== 'string') {
      return value;
    }
    try {
      return JSON.parse(value);
    } catch (error) {
      return null;
    }
  }

  async function command(payload) {
    try {
      const reply = parseNative(await hostCall('Command', JSON.stringify(payload)));
      if (reply && typeof reply === 'object') {
        return reply;
      }
      return { ok: false, error: 'The app did not answer.' };
    } catch (error) {
      return { ok: false, error: 'The app did not answer.' };
    }
  }

  async function refresh() {
    if (state.refreshing) {
      state.refreshQueued = true;
      return;
    }
    state.refreshing = true;
    try {
      do {
        state.refreshQueued = false;
        const reply = await command({ cmd: 'get_state' });
        if (reply && reply.ok && reply.state) {
          applySnapshot(reply.state);
        }
      } while (state.refreshQueued);
    } finally {
      state.refreshing = false;
    }
  }

  async function pollHost() {
    if (state.polling || !hostAvailable()) {
      return;
    }
    state.polling = true;
    try {
      const events = parseNative(await hostCall('Poll'));
      if (Array.isArray(events) && events.length > 0) {
        await refresh();
      }
    } catch (error) {
      // Keep the last snapshot; the next poll will try again.
    } finally {
      state.polling = false;
    }
  }

  function showToast(level, message) {
    if (!message) {
      return;
    }
    const normalized = level === 'error' || level === 'success' ? level : 'info';
    els.toast.textContent = message;
    els.toast.className = 'toast ' + normalized;
    els.toast.hidden = false;
    window.clearTimeout(state.toastTimer);
    state.toastTimer = window.setTimeout(function () {
      els.toast.hidden = true;
    }, normalized === 'error' ? 6000 : 4500);
  }

  // ---------------------------------------------------------------------
  // Snapshot rendering
  // ---------------------------------------------------------------------

  function applySnapshot(snapshot) {
    if (!snapshot || typeof snapshot !== 'object') {
      return;
    }
    state.snapshot = snapshot;

    const notice = snapshot.notice;
    if (notice && typeof notice.seq === 'number' && notice.seq > state.lastNoticeSeq) {
      state.lastNoticeSeq = notice.seq;
      showToast(notice.level || 'info', notice.message || '');
    }

    renderConnection();
    renderDevice();
    renderCards();
    renderTransfers();
    updateComposer();
  }

  function renderDevice() {
    const device = state.snapshot && state.snapshot.device ? state.snapshot.device : {};
    const title = device.name ? device.name + "'s Code" : 'Your Code';
    if (els.codeTitle.textContent !== title) {
      els.codeTitle.textContent = title;
    }
    const code = device.code || '······';
    if (els.deviceCode.textContent !== code) {
      els.deviceCode.textContent = code;
    }
    els.copyCode.disabled = !device.code;
  }

  function renderConnection() {
    const connection = (state.snapshot && state.snapshot.connection) || {};
    const offline = connection.state === 'offline';

    if (offline) {
      const reason = String(connection.error || 'Relay unavailable.');
      const sentence = /[.!?…]$/.test(reason) ? reason : reason + '.';
      els.connectionNote.textContent = sentence + ' Retrying…';
      els.connectionNote.hidden = false;
    } else {
      els.connectionNote.textContent = '';
      els.connectionNote.hidden = true;
    }
  }

  // ---------------------------------------------------------------------
  // Latest Transfers cards
  // ---------------------------------------------------------------------

  function cardMarkup(shortcut, active) {
    const code = escapeHtml(shortcut.code);
    const name = escapeHtml(shortcut.name || shortcut.code);
    const color = sanitizeColor(shortcut.color);
    const stack = fontStack(shortcut.font);
    const platform = platformInfo(shortcut.platform);
    return (
      '<article class="pc-card' + (active ? ' is-active' : '') + '" data-card-code="' + code + '" ' +
        'tabindex="0" role="button" title="Click to use. Right-click to edit." ' +
        'aria-label="' + name + ', ' + code + '. Click to use, right-click to edit." ' +
        'style="background:' + color + '; font-family:' + stack + '">' +
        '<div class="pc-card-name">' + name + '</div>' +
        '<div class="pc-card-os">' + platform.icon + '<span>' + escapeHtml(platform.label) + '</span></div>' +
        '<div class="pc-card-code">' + code + '</div>' +
      '</article>'
    );
  }

  function updateCardActive() {
    const current = normalizeCode(els.recipientCode.value);
    Array.from(els.cards.querySelectorAll('.pc-card')).forEach(function (card) {
      card.classList.toggle('is-active', card.dataset.cardCode === current);
    });
  }

  function renderCards() {
    const shortcuts = state.snapshot && Array.isArray(state.snapshot.shortcuts) ? state.snapshot.shortcuts : [];
    els.cardsEmpty.hidden = shortcuts.length > 0;
    els.cards.innerHTML = shortcuts.map(function (shortcut) {
      return cardMarkup(shortcut, normalizeCode(els.recipientCode.value) === shortcut.code);
    }).join('');
  }

  function findShortcut(code) {
    const shortcuts = state.snapshot && Array.isArray(state.snapshot.shortcuts) ? state.snapshot.shortcuts : [];
    return shortcuts.find(function (item) { return item.code === code; }) || null;
  }

  function useCard(code) {
    els.recipientCode.value = normalizeCode(code);
    state.recipientTouched = true;
    updateCardActive();
    updateComposer();
    els.chooseFiles.focus();
  }

  // ---------------------------------------------------------------------
  // Right-click card editor
  // ---------------------------------------------------------------------

  function updateEditorPreview() {
    if (!state.editing) {
      return;
    }
    const editing = state.editing;
    const name = editing.name.trim() || editing.code;
    const platform = platformInfo(editing.platform);
    els.editorPreview.style.background = editing.color;
    els.editorPreview.style.fontFamily = fontStack(editing.font);
    els.editorPreview.innerHTML =
      '<div class="preview-name">' + escapeHtml(name) + '</div>' +
      '<div class="preview-os">' + platform.icon + '<span>' + escapeHtml(platform.label) + '</span></div>' +
      '<div class="preview-code">' + escapeHtml(editing.code) + '</div>';
  }

  function renderEditor() {
    const editing = state.editing;
    if (!editing) {
      return;
    }
    updateEditorPreview();
    els.editorSwatches.innerHTML = CARD_COLORS.map(function (color) {
      return (
        '<button class="swatch' + (color === editing.color ? ' is-selected' : '') + '" type="button" ' +
        'data-color="' + color + '" style="background:' + color + '" title="' + color + '" ' +
        'aria-label="Color ' + color + '"></button>'
      );
    }).join('');
    els.editorFonts.innerHTML = Object.keys(CARD_FONTS).map(function (key) {
      return (
        '<button class="font-option' + (key === editing.font ? ' is-selected' : '') + '" type="button" ' +
        'data-font="' + key + '" style="font-family:' + CARD_FONTS[key].stack + '">' +
        escapeHtml(CARD_FONTS[key].label) + '</button>'
      );
    }).join('');
  }

  function positionEditor(x, y) {
    const rect = els.pcEditor.getBoundingClientRect();
    let left = x;
    let top = y;
    if (left + rect.width > window.innerWidth - 12) {
      left = window.innerWidth - rect.width - 12;
    }
    if (top + rect.height > window.innerHeight - 12) {
      top = window.innerHeight - rect.height - 12;
    }
    els.pcEditor.style.left = Math.max(12, left) + 'px';
    els.pcEditor.style.top = Math.max(12, top) + 'px';
  }

  function openEditor(code, x, y) {
    const shortcut = findShortcut(code);
    if (!shortcut) {
      return;
    }
    state.editing = {
      code: shortcut.code,
      name: shortcut.name || shortcut.code,
      platform: shortcut.platform || '',
      color: sanitizeColor(shortcut.color),
      font: fontKey(shortcut.font)
    };
    els.editorCode.textContent = shortcut.code;
    els.editorName.value = state.editing.name;
    renderEditor();
    els.pcEditor.hidden = false;
    positionEditor(x, y);
    els.editorName.focus();
    els.editorName.select();
  }

  function closeEditor() {
    state.editing = null;
    els.pcEditor.hidden = true;
  }

  function randomCardColor() {
    if (!state.editing) {
      return CARD_COLORS[0];
    }
    const options = CARD_COLORS.filter(function (color) { return color !== state.editing.color; });
    const pool = options.length > 0 ? options : CARD_COLORS;
    return pool[Math.floor(Math.random() * pool.length)];
  }

  async function saveEditor() {
    if (!state.editing) {
      return;
    }
    const editing = state.editing;
    els.editorSave.disabled = true;
    const reply = await command({
      cmd: 'update_shortcut',
      code: editing.code,
      name: els.editorName.value.trim(),
      color: editing.color,
      font: editing.font
    });
    els.editorSave.disabled = false;
    if (reply && reply.ok) {
      closeEditor();
      await refresh();
    } else {
      showToast('error', (reply && reply.error) || 'Could not save the changes.');
    }
  }

  async function removeEditingCard() {
    if (!state.editing) {
      return;
    }
    const code = state.editing.code;
    closeEditor();
    const reply = await command({ cmd: 'remove_shortcut', code: code });
    if (reply && reply.ok === false) {
      showToast('error', reply.error || 'Could not remove the card.');
    }
    await refresh();
  }

  // ---------------------------------------------------------------------
  // Active / recent transfer rows
  // ---------------------------------------------------------------------

  function transferFileList(files) {
    if (!Array.isArray(files) || files.length === 0) {
      return '';
    }
    const rows = files.map(function (file) {
      return (
        '<li><span class="file-name">' + escapeHtml(file.name) + '</span>' +
        '<span class="file-size">' + escapeHtml(formatBytes(file.size)) + '</span></li>'
      );
    });
    return '<ul class="transfer-files" aria-label="Files">' + rows.join('') + '</ul>';
  }

  function actionButton(action, label, variant, busy) {
    return (
      '<button class="btn ' + variant + '" type="button" data-action="' + action + '"' +
      (busy ? ' disabled' : '') + '>' + label + '</button>'
    );
  }

  function transferTemplate(transfer, busy) {
    const files = Array.isArray(transfer.files) ? transfer.files : [];
    const total = Number(transfer.total_bytes) || 0;
    const countLabel = fileCountLabel(files);
    const direction = transfer.direction === 'receive' ? 'receive' : 'send';
    const stateName = transfer.state || '';
    const peer = escapeHtml(transfer.peer_code || '');
    const peerName = escapeHtml(transfer.peer_name || transfer.peer_code || 'device');
    const route = escapeHtml(routeLabel(transfer.route));

    let peerLabel = '';
    let title = peerName;
    let sub = '';
    let subIsError = false;
    let body = '';
    let meta = '';
    let extra = '';
    let actions = [];

    if (stateName === 'incoming') {
      peerLabel = peer;
      title = peerName + ' wants to send ' + escapeHtml(countLabel);
      body = transferFileList(files);
      actions = [
        actionButton('accept', 'Accept', 'btn-primary', busy),
        actionButton('decline', 'Decline', 'btn-secondary', busy)
      ];
    } else if (stateName === 'waiting') {
      peerLabel = 'to ' + peer;
      title = 'Sending ' + escapeHtml(countLabel);
      body = transferFileList(files);
      meta = '<span>Waiting for ' + peer + ' to accept.</span>';
      actions = [actionButton('cancel', 'Cancel', 'btn-secondary', busy)];
    } else if (stateName === 'connecting') {
      peerLabel = (direction === 'send' ? 'to ' : 'from ') + peer;
      title = direction === 'send' ? 'Connecting' : 'Connecting to ' + peerName;
      body = transferFileList(files);
      actions = [actionButton('cancel', 'Cancel', 'btn-secondary', busy)];
    } else if (stateName === 'transferring') {
      peerLabel = route;
      title = direction === 'send' ? 'Sending to ' + peer : 'Receiving from ' + peerName;
      body =
        '<p class="current-file" data-role="current-file">Preparing…</p>' +
        '<div class="progress" role="progressbar" aria-label="Progress" aria-valuemin="0" ' +
        'aria-valuemax="100" aria-valuenow="0" data-role="progress">' +
        '<div class="progress-fill" data-role="progress-fill"></div></div>' +
        '<div class="transfer-meta"><span data-role="progress-text"></span></div>' +
        transferFileList(files);
      actions = [actionButton('cancel', 'Cancel', 'btn-secondary', busy)];
    } else if (stateName === 'completed') {
      peerLabel = route;
      if (direction === 'send') {
        title = 'Sent to ' + peer;
        meta = '<span>' + escapeHtml(countLabel) + '</span><span class="meta-dot">·</span><span>' +
          escapeHtml(formatBytes(total)) + '</span>';
        actions = [actionButton('dismiss', 'Dismiss', 'btn-secondary', busy)];
      } else {
        title = 'Received from ' + peerName;
        meta = '<span>' + escapeHtml(countLabel) + '</span><span class="meta-dot">·</span><span>' +
          escapeHtml(formatBytes(total)) + '</span>';
        extra = '<div class="transfer-save">Saved to <span class="path">' +
          escapeHtml(transfer.save_dir || '') + '</span></div>';
        actions = [
          actionButton('show-folder', 'Show folder', 'btn-secondary', busy),
          actionButton('dismiss', 'Dismiss', 'btn-secondary', busy)
        ];
      }
    } else if (stateName === 'declined') {
      peerLabel = (direction === 'send' ? 'to ' : 'from ') + peer;
      title = 'Request declined';
      sub = direction === 'send' ? peer + ' declined.' : 'You declined the request from ' + peer + '.';
      actions = [actionButton('dismiss', 'Dismiss', 'btn-secondary', busy)];
    } else if (stateName === 'cancelled') {
      peerLabel = (direction === 'send' ? 'to ' : 'from ') + peer;
      title = 'Cancelled';
      sub = direction === 'send' ? 'Transfer to ' + peer + ' was cancelled.' : 'Transfer from ' + peer + ' was cancelled.';
      actions = [actionButton('dismiss', 'Dismiss', 'btn-secondary', busy)];
    } else if (stateName === 'failed') {
      peerLabel = (direction === 'send' ? 'to ' : 'from ') + peer;
      title = 'Transfer failed';
      sub = transfer.error || 'Something went wrong.';
      subIsError = true;
      actions = [actionButton('dismiss', 'Dismiss', 'btn-secondary', busy)];
    } else {
      peerLabel = peer;
    }

    const headHtml =
      '<div class="transfer-head">' +
        '<p class="transfer-title">' + title + '</p>' +
        (peerLabel ? '<span class="transfer-peer">' + peerLabel + '</span>' : '') +
      '</div>';
    const subHtml = sub
      ? '<p class="transfer-sub' + (subIsError ? ' is-error' : '') + '">' + escapeHtml(sub) + '</p>'
      : '';
    const metaHtml = meta ? '<div class="transfer-meta">' + meta + '</div>' : '';
    const actionsHtml = actions.length
      ? '<div class="transfer-actions">' + actions.join('') + '</div>'
      : '';

    return headHtml + subHtml + body + metaHtml + extra + actionsHtml;
  }

  function transferSignature(transfer, busy) {
    const files = Array.isArray(transfer.files) ? transfer.files : [];
    return [
      transfer.direction,
      transfer.state,
      transfer.peer_code,
      transfer.peer_name,
      files.map(function (file) { return file.name + ':' + file.size; }).join(','),
      transfer.total_bytes,
      transfer.save_dir || '',
      transfer.route || '',
      busy ? '1' : '0'
    ].join('\u001f');
  }

  function updateTransferProgress(node, transfer) {
    const fill = node.querySelector('[data-role="progress-fill"]');
    if (!fill) {
      return;
    }
    const total = Number(transfer.total_bytes) || 0;
    const bytes = Math.max(0, Math.min(Number(transfer.bytes_transferred) || 0, total > 0 ? total : Number.MAX_SAFE_INTEGER));
    let percent = total > 0 ? Math.floor((bytes * 100) / total) : 0;
    if (transfer.state === 'completed') {
      percent = 100;
    }
    percent = Math.max(0, Math.min(100, percent));

    fill.style.width = percent + '%';
    const bar = fill.parentElement;
    if (bar) {
      bar.setAttribute('aria-valuenow', String(percent));
    }
    const text = node.querySelector('[data-role="progress-text"]');
    if (text) {
      text.textContent = formatBytes(bytes) + ' / ' + formatBytes(total) + ' · ' + percent + '%';
    }
    const current = node.querySelector('[data-role="current-file"]');
    if (current) {
      current.textContent = transfer.current_file ? 'Current: ' + transfer.current_file : 'Preparing…';
    }
  }

  function renderTransfers() {
    const snapshot = state.snapshot;
    if (!snapshot) {
      return;
    }
    const transfers = Array.isArray(snapshot.transfers) ? snapshot.transfers.slice() : [];
    const ids = new Set(transfers.map(function (transfer) { return transfer.id; }));

    state.busy.forEach(function (id) {
      if (!ids.has(id)) {
        state.busy.delete(id);
      }
    });

    const active = transfers.filter(function (transfer) { return !TERMINAL_STATES.has(transfer.state); }).reverse();
    const finished = transfers.filter(function (transfer) { return TERMINAL_STATES.has(transfer.state); }).reverse();
    const ordered = active.concat(finished);
    const wanted = new Set(ordered.map(function (transfer) { return transfer.id; }));
    const list = els.transfersList;

    Array.from(list.children).forEach(function (node) {
      if (!wanted.has(node.dataset.transferId)) {
        node.remove();
      }
    });

    ordered.forEach(function (transfer, index) {
      const busy = state.busy.has(transfer.id);
      const signature = transferSignature(transfer, busy);
      let node = Array.from(list.children).find(function (candidate) {
        return candidate.dataset.transferId === transfer.id;
      }) || null;

      if (!node || node.dataset.signature !== signature) {
        const fresh = document.createElement('article');
        fresh.className = 'transfer' + (transfer.state === 'incoming' ? ' is-incoming' : '');
        fresh.dataset.transferId = transfer.id;
        fresh.dataset.signature = signature;
        fresh.innerHTML = transferTemplate(transfer, busy);
        if (node) {
          node.replaceWith(fresh);
        } else {
          list.appendChild(fresh);
        }
        node = fresh;
      }

      const atIndex = list.children[index];
      if (atIndex !== node) {
        list.insertBefore(node, atIndex || null);
      }
      updateTransferProgress(node, transfer);
    });

    els.transfersSection.hidden = ordered.length === 0;
  }

  // ---------------------------------------------------------------------
  // Send bar (recipient code + files)
  // ---------------------------------------------------------------------

  function renderSelectedFiles() {
    const files = state.selectedFiles;
    if (files.length === 0) {
      els.selectedFiles.hidden = true;
      els.selectedFiles.innerHTML = '';
      els.fileSummary.textContent = '4 TB max per transfer';
    } else {
      const total = files.reduce(function (sum, file) { return sum + (Number(file.size) || 0); }, 0);
      els.fileSummary.textContent = fileCountLabel(files) + ' · ' + formatBytes(total);
      els.selectedFiles.innerHTML = files.map(function (file, index) {
        return (
          '<li>' +
            '<span class="file-name" title="' + escapeHtml(file.path || '') + '">' + escapeHtml(file.name) + '</span>' +
            '<span class="file-size">' + escapeHtml(formatBytes(file.size)) + '</span>' +
            '<button class="link-btn" type="button" data-remove-index="' + index + '" ' +
            'aria-label="Remove ' + escapeHtml(file.name) + '">Remove</button>' +
          '</li>'
        );
      }).join('');
      els.selectedFiles.hidden = false;
    }
    updateComposer();
  }

  function updateComposer() {
    const code = normalizeCode(els.recipientCode.value);
    const codeOk = isValidCode(code);
    const filesOk = state.selectedFiles.length > 0;
    const connection = state.snapshot && state.snapshot.connection ? state.snapshot.connection.state : 'connecting';
    const online = connection === 'online';
    const ownCode = state.snapshot && state.snapshot.device ? state.snapshot.device.code : '';

    let error = '';
    if (state.recipientTouched) {
      if (!codeOk) {
        error = 'Enter a 6-character code.';
      } else if (code === ownCode) {
        error = 'That is your own code.';
      } else if (!filesOk) {
        error = 'Choose at least one file.';
      }
    }

    els.sendError.textContent = error;
    els.sendError.hidden = !error;
    els.sendBtn.disabled = !codeOk || !filesOk || !online || state.sending;
  }

  async function sendRequest() {
    if (state.sending) {
      return;
    }
    const to = normalizeCode(els.recipientCode.value);
    if (!isValidCode(to) || state.selectedFiles.length === 0 || !state.snapshot ||
        state.snapshot.connection.state !== 'online') {
      state.recipientTouched = true;
      updateComposer();
      return;
    }
    const files = state.selectedFiles.map(function (file) { return file.path; });
    state.sending = true;
    updateComposer();
    const reply = await command({ cmd: 'send_request', to: to, files: files });
    state.sending = false;
    if (reply && reply.ok) {
      state.selectedFiles = [];
      els.recipientCode.value = '';
      state.recipientTouched = false;
      renderSelectedFiles();
      await refresh();
    } else {
      showToast('error', (reply && reply.error) || 'Could not send the request.');
    }
    updateComposer();
  }

  async function chooseFiles() {
    if (!hostHas('ChooseFiles')) {
      return;
    }
    let result;
    try {
      result = parseNative(await hostCall('ChooseFiles'));
    } catch (error) {
      showToast('error', 'The file picker did not respond.');
      return;
    }
    if (!Array.isArray(result)) {
      if (result && result.error) {
        showToast('error', result.error);
      }
      return;
    }
    if (result.length === 0) {
      return; // Dialog cancelled: keep the current selection.
    }
    if (result.length > 2000) {
      showToast('error', 'Too many files selected. Choose at most 2000 files.');
      return;
    }
    state.selectedFiles = result;
    renderSelectedFiles();
  }

  async function copyCode() {
    const code = state.snapshot && state.snapshot.device ? state.snapshot.device.code : '';
    if (!code) {
      return;
    }
    let copied = false;
    try {
      if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
        await navigator.clipboard.writeText(code);
        copied = true;
      }
    } catch (error) {
      copied = false;
    }
    if (!copied) {
      const helper = document.createElement('textarea');
      helper.value = code;
      helper.setAttribute('readonly', '');
      helper.style.position = 'fixed';
      helper.style.left = '-9999px';
      document.body.appendChild(helper);
      helper.select();
      try {
        copied = document.execCommand('copy');
      } catch (error) {
        copied = false;
      }
      helper.remove();
    }
    if (!copied) {
      showToast('error', 'Could not copy. Select the code and copy it manually.');
      return;
    }
    els.copyCode.textContent = 'Copied';
    window.clearTimeout(state.copyTimer);
    state.copyTimer = window.setTimeout(function () {
      els.copyCode.textContent = 'Copy code';
    }, 1600);
  }

  // ---------------------------------------------------------------------
  // Transfer actions
  // ---------------------------------------------------------------------

  function findTransfer(id) {
    if (!state.snapshot || !Array.isArray(state.snapshot.transfers)) {
      return null;
    }
    return state.snapshot.transfers.find(function (transfer) { return transfer.id === id; }) || null;
  }

  async function handleShowFolder(id) {
    const transfer = findTransfer(id);
    const path = transfer && transfer.save_dir ? transfer.save_dir : '';
    if (!path || !hostHas('OpenFolder')) {
      return;
    }
    let result = null;
    try {
      result = parseNative(await hostCall('OpenFolder', path));
    } catch (error) {
      result = null;
    }
    if (!result || !result.ok) {
      showToast('error', (result && result.error) || 'Could not open the folder.');
    }
  }

  async function handleTransferAction(button) {
    const card = button.closest('[data-transfer-id]');
    if (!card) {
      return;
    }
    const id = card.dataset.transferId;
    const action = button.dataset.action;
    if (action === 'show-folder') {
      await handleShowFolder(id);
      return;
    }
    if (state.busy.has(id)) {
      return;
    }

    state.busy.add(id);
    renderTransfers();
    let reply = null;
    try {
      if (action === 'accept') {
        if (!hostHas('ChooseFolder')) {
          showToast('error', 'The folder picker is unavailable.');
          return;
        }
        const pick = parseNative(await hostCall('ChooseFolder'));
        if (!pick || pick.error) {
          showToast('error', (pick && pick.error) || 'Could not open the folder picker.');
          return;
        }
        if (!pick.path) {
          return; // Cancelled: the request stays pending.
        }
        reply = await command({ cmd: 'respond_request', request_id: id, accept: true, save_dir: pick.path });
      } else if (action === 'decline') {
        reply = await command({ cmd: 'respond_request', request_id: id, accept: false });
      } else if (action === 'cancel') {
        reply = await command({ cmd: 'cancel_transfer', transfer_id: id });
      } else if (action === 'dismiss') {
        reply = await command({ cmd: 'dismiss_transfer', transfer_id: id });
      }
      if (reply && reply.ok === false) {
        showToast('error', reply.error || 'That action could not be completed.');
      }
      await refresh();
    } catch (error) {
      showToast('error', 'The action could not be completed.');
    } finally {
      state.busy.delete(id);
      renderTransfers();
    }
  }

  // ---------------------------------------------------------------------
  // Wiring
  // ---------------------------------------------------------------------

  function wireEvents() {
    els.recipientCode.addEventListener('input', function () {
      const cleaned = normalizeCode(els.recipientCode.value);
      if (els.recipientCode.value !== cleaned) {
        els.recipientCode.value = cleaned;
      }
      updateCardActive();
      updateComposer();
    });
    els.recipientCode.addEventListener('blur', function () {
      state.recipientTouched = true;
      updateComposer();
    });
    els.recipientCode.addEventListener('keydown', function (event) {
      if (event.key === 'Enter' && !els.sendBtn.disabled) {
        event.preventDefault();
        sendRequest();
      }
    });

    els.chooseFiles.addEventListener('click', chooseFiles);
    els.sendBtn.addEventListener('click', sendRequest);
    els.copyCode.addEventListener('click', copyCode);

    els.brandLink.addEventListener('click', async function () {
      if (hostHas('OpenGitHub')) {
        try {
          const reply = parseNative(await hostCall('OpenGitHub'));
          if (reply && reply.ok === false) {
            showToast('error', reply.error || 'Could not open GitHub.');
          }
        } catch (error) {
          showToast('error', 'Could not open GitHub.');
        }
      } else {
        window.open('https://github.com/JetArndt/fragd', '_blank', 'noopener');
      }
    });

    els.selectedFiles.addEventListener('click', function (event) {
      const button = event.target.closest('button[data-remove-index]');
      if (!button) {
        return;
      }
      const index = Number(button.dataset.removeIndex);
      if (Number.isInteger(index) && index >= 0 && index < state.selectedFiles.length) {
        state.selectedFiles.splice(index, 1);
        renderSelectedFiles();
      }
    });

    els.transfersList.addEventListener('click', function (event) {
      const button = event.target.closest('button[data-action]');
      if (button) {
        handleTransferAction(button);
      }
    });

    // Cards: click to use, right-click to edit.
    els.cards.addEventListener('click', function (event) {
      const card = event.target.closest('.pc-card');
      if (card) {
        useCard(card.dataset.cardCode);
      }
    });
    els.cards.addEventListener('keydown', function (event) {
      const card = event.target.closest('.pc-card');
      if (card && (event.key === 'Enter' || event.key === ' ')) {
        event.preventDefault();
        useCard(card.dataset.cardCode);
      }
    });
    els.cards.addEventListener('contextmenu', function (event) {
      const card = event.target.closest('.pc-card');
      if (!card) {
        return;
      }
      event.preventDefault();
      openEditor(card.dataset.cardCode, event.clientX, event.clientY);
    });

    els.editorName.addEventListener('input', function () {
      if (state.editing) {
        state.editing.name = els.editorName.value;
        updateEditorPreview();
      }
    });
    els.editorName.addEventListener('keydown', function (event) {
      if (event.key === 'Enter') {
        event.preventDefault();
        saveEditor();
      }
    });
    els.editorSwatches.addEventListener('click', function (event) {
      const swatch = event.target.closest('button[data-color]');
      if (!swatch || !state.editing) {
        return;
      }
      state.editing.color = swatch.dataset.color;
      renderEditor();
    });
    els.editorFonts.addEventListener('click', function (event) {
      const option = event.target.closest('button[data-font]');
      if (!option || !state.editing) {
        return;
      }
      state.editing.font = fontKey(option.dataset.font);
      renderEditor();
    });
    els.editorRandomColor.addEventListener('click', function () {
      if (!state.editing) {
        return;
      }
      state.editing.color = randomCardColor();
      renderEditor();
    });
    els.editorSave.addEventListener('click', saveEditor);
    els.editorCancel.addEventListener('click', closeEditor);
    els.editorRemove.addEventListener('click', removeEditingCard);

    document.addEventListener('pointerdown', function (event) {
      if (!els.pcEditor.hidden && !els.pcEditor.contains(event.target)) {
        closeEditor();
      }
    });
    document.addEventListener('keydown', function (event) {
      if (event.key === 'Escape' && !els.pcEditor.hidden) {
        closeEditor();
      }
    });
    window.addEventListener('resize', closeEditor);
    window.addEventListener('scroll', closeEditor, true);
  }

  async function init() {
    wireEvents();
    updateComposer();
    if (!hostAvailable()) {
      els.connectionNote.textContent = 'Open FRAGD with its desktop app to connect.';
      els.connectionNote.hidden = false;
      return;
    }
    await refresh();
    window.setInterval(pollHost, POLL_INTERVAL_MS);
  }

  init();
})();
