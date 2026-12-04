(function () {
  const landscape = document.getElementById('reader-landscape');
  const portrait = document.getElementById('reader-portrait');
  const status = document.getElementById('reader-orientation-status');
  if (!landscape && !portrait) return;
  let statusTimer = null;

  function setStatus(message) {
    if (!status) return;
    status.textContent = message || '';
    status.hidden = !message;
    if (statusTimer) clearTimeout(statusTimer);
    if (message) {
      statusTimer = setTimeout(function () {
        status.hidden = true;
        status.textContent = '';
      }, 4000);
    }
  }

  function updateActive() {
    const type = (window.screen && screen.orientation && screen.orientation.type) || '';
    if (landscape) landscape.classList.toggle('active', type.indexOf('landscape') === 0);
    if (portrait) portrait.classList.toggle('active', type.indexOf('portrait') === 0);
  }

  async function requestFullscreen() {
    if (document.fullscreenElement) return;
    const request = document.documentElement.requestFullscreen;
    if (typeof request === 'function') {
      try { await request.call(document.documentElement); } catch (error) { /* ignore */ }
    }
  }

  async function lock(type) {
    if (!window.screen || !screen.orientation || typeof screen.orientation.lock !== 'function') {
      setStatus('当前浏览器不支持屏幕方向锁定');
      return;
    }
    const label = type === 'landscape' ? '横屏' : '竖屏';
    try {
      await screen.orientation.lock(type);
      setStatus('已锁定' + label);
      updateActive();
      return;
    } catch (error) {
      /* Many browsers require fullscreen before locking. */
    }
    try {
      await requestFullscreen();
      await screen.orientation.lock(type);
      setStatus('已锁定' + label);
      updateActive();
    } catch (error) {
      setStatus('方向锁定失败：' + (error && error.message ? error.message : '浏览器可能不支持'));
    }
  }

  if (landscape) landscape.addEventListener('click', function (event) {
    event.stopPropagation();
    lock('landscape');
  });
  if (portrait) portrait.addEventListener('click', function (event) {
    event.stopPropagation();
    lock('portrait');
  });
  if (window.screen && screen.orientation && screen.orientation.addEventListener) {
    screen.orientation.addEventListener('change', updateActive);
  }
  updateActive();
})();
