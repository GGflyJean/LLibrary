(function () {
  const maximize = document.getElementById('reader-maximize');
  const restore = document.getElementById('reader-restore');
  const body = document.body;
  if (!body) return;

  function setMaximized(value) {
    body.classList.toggle('reader-maximized', value);
    if (restore) restore.hidden = !value;
    if (value) {
      if (window.llibraryPanels) window.llibraryPanels.closeAll();
      const settings = document.getElementById('reader-settings');
      if (settings) settings.hidden = true;
    }
  }

  if (maximize) maximize.addEventListener('click', function () { setMaximized(true); });
  if (restore) restore.addEventListener('click', function () { setMaximized(false); });
  document.addEventListener('keydown', function (event) {
    if (event.key === 'Escape' && body.classList.contains('reader-maximized')) {
      setMaximized(false);
    }
  });
})();
