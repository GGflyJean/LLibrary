(function () {
  const body = document.body;
  const workId = body && body.dataset ? body.dataset.workId : '';
  const panel = document.getElementById('reader-bookmarks');
  if (!panel || !workId) return;

  const form = document.getElementById('bookmark-form');
  const list = document.getElementById('bookmark-list');
  const nameInput = document.getElementById('bookmark-name');
  const addButton = document.getElementById('bookmark-add');
  const status = document.getElementById('bookmark-status');
  const toggle = document.getElementById('reader-bookmark-toggle');
  const close = document.getElementById('reader-bookmarks-close');
  const tocPanel = document.getElementById('reader-toc');
  let bookmarks = [];
  let adding = false;
  let deleteTimer = null;

  function url() {
    return '/api/bookmarks/' + encodeURIComponent(workId);
  }

  function setStatus(message, kind) {
    if (!status) return;
    status.textContent = message || '';
    status.hidden = !message;
    status.dataset.kind = kind || '';
  }

  function open() {
    panel.hidden = false;
    if (tocPanel) tocPanel.hidden = true;
    setStatus('');
    load();
  }

  function closePanel() {
    panel.hidden = true;
  }

  async function load() {
    if (list) list.textContent = '正在加载书签…';
    try {
      const response = await fetch(url(), { credentials: 'same-origin' });
      bookmarks = response.ok ? await response.json() : [];
    } catch (error) {
      bookmarks = [];
    }
    render();
  }

  function render() {
    if (!list) return;
    list.replaceChildren();
    if (!bookmarks.length) {
      const empty = document.createElement('p');
      empty.className = 'bookmark-empty';
      empty.textContent = '还没有书签，输入名称后添加当前位置。';
      list.appendChild(empty);
      return;
    }
    bookmarks.forEach(function (bookmark) {
      const row = document.createElement('div');
      row.className = 'bookmark-item';

      const jump = document.createElement('button');
      jump.type = 'button';
      jump.className = 'bookmark-jump';
      jump.textContent = bookmark.name || 'default';
      jump.addEventListener('click', function () { jumpTo(bookmark); });

      const remove = document.createElement('button');
      remove.type = 'button';
      remove.className = 'bookmark-delete';
      remove.textContent = '删除';
      remove.addEventListener('click', function () { removeBookmark(bookmark, remove); });

      row.append(jump, remove);
      list.appendChild(row);
    });
  }

  function jumpTo(bookmark) {
    if (typeof window.llibraryJumpTo === 'function') {
      window.llibraryJumpTo(bookmark);
    }
    closePanel();
  }

  function currentLocation() {
    try {
      const fn = window.llibraryCurrentLocation;
      if (typeof fn !== 'function') return null;
      const current = fn();
      if (!current || typeof current !== 'object') return null;
      if (!current.locator) return null;
      current.percent = Number(current.percent);
      if (!Number.isFinite(current.percent)) current.percent = 0;
      current.file_id = Number(current.file_id) || 0;
      return current;
    } catch (error) {
      return null;
    }
  }

  function waitForLocation(timeout) {
    return new Promise(function (resolve) {
      const started = Date.now();
      (function poll() {
        const current = currentLocation();
        if (current) {
          resolve(current);
          return;
        }
        if (Date.now() - started >= timeout) {
          resolve(null);
          return;
        }
        setTimeout(poll, 150);
      })();
    });
  }

  async function addBookmark(event) {
    if (event) event.preventDefault();
    if (adding) return;
    adding = true;
    if (addButton) {
      addButton.disabled = true;
      addButton.textContent = '保存中…';
    }
    if (nameInput) nameInput.blur();
    setStatus('正在定位当前位置…');
    try {
      const current = await waitForLocation(3000);
      if (!current) {
        setStatus('当前位置暂不可用，请等阅读器加载完成后再试。', 'error');
        return;
      }
      const name = (nameInput && nameInput.value ? nameInput.value : '').trim() || 'default';
      let response;
      try {
        response = await fetch(url(), {
          method: 'POST',
          credentials: 'same-origin',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            name: name,
            file_id: current.file_id,
            format: current.format,
            locator: current.locator,
            percent: current.percent
          })
        });
      } catch (error) {
        setStatus('添加书签失败：' + (error && error.message ? error.message : '网络错误'), 'error');
        return;
      }
      if (response.status === 409) {
        setStatus('每本书最多保存 10 张书签，请先删除旧书签。', 'error');
        return;
      }
      if (!response.ok) {
        setStatus('添加书签失败：HTTP ' + response.status, 'error');
        return;
      }
      if (nameInput) nameInput.value = '';
      setStatus('已添加书签。', 'ok');
      await load();
    } finally {
      adding = false;
      if (addButton) {
        addButton.disabled = false;
        addButton.textContent = '添加当前位置';
      }
    }
  }

  function resetDeleteButton(button) {
    if (!button) return;
    button.dataset.confirm = '';
    button.textContent = '删除';
    button.classList.remove('confirming');
  }

  async function removeBookmark(bookmark, button) {
    if (button && button.dataset.confirm !== '1') {
      if (deleteTimer) clearTimeout(deleteTimer);
      document.querySelectorAll('.bookmark-delete.confirming').forEach(function (item) {
        resetDeleteButton(item);
      });
      button.dataset.confirm = '1';
      button.textContent = '确认删除';
      button.classList.add('confirming');
      deleteTimer = setTimeout(function () { resetDeleteButton(button); }, 4000);
      return;
    }
    if (deleteTimer) {
      clearTimeout(deleteTimer);
      deleteTimer = null;
    }
    if (button) button.disabled = true;
    try {
      const response = await fetch('/api/bookmarks/' + encodeURIComponent(bookmark.id), {
        method: 'DELETE',
        credentials: 'same-origin'
      });
      if (!response.ok) {
        setStatus('删除书签失败：HTTP ' + response.status, 'error');
        resetDeleteButton(button);
        if (button) button.disabled = false;
        return;
      }
      setStatus('已删除书签。', 'ok');
      await load();
    } catch (error) {
      setStatus('删除书签失败：' + (error && error.message ? error.message : '网络错误'), 'error');
      resetDeleteButton(button);
      if (button) button.disabled = false;
    }
  }

  if (toggle) toggle.addEventListener('click', open);
  if (close) close.addEventListener('click', closePanel);
  if (form) form.addEventListener('submit', addBookmark);

  document.addEventListener('click', function (event) {
    if (!(event.target instanceof Element)) return;
    if (event.target.closest('#reader-toc-toggle')) closePanel();
  }, true);
})();
