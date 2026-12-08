(function () {
  const DBLCLICK_KEY = 'llibrary:dblclick-next';
  const EYE_KEY = 'llibrary:eye-protection';
  const panel = document.getElementById('reader-settings');
  const toggle = document.getElementById('reader-settings-toggle');
  const close = document.getElementById('reader-settings-close');
  const checkbox = document.getElementById('reader-dblclick-toggle');
  const eyeCheckbox = document.getElementById('reader-eye-protection');

  function doubleClickEnabled() {
    return localStorage.getItem(DBLCLICK_KEY) !== '0';
  }

  function eyeEnabled() {
    return localStorage.getItem(EYE_KEY) === '1';
  }

  function applyEye(enabled) {
    document.body.classList.toggle('reader-eye', enabled);
    if (eyeCheckbox) eyeCheckbox.checked = enabled;
    if (typeof window.llibraryApplyEyeProtection === 'function') {
      try { window.llibraryApplyEyeProtection(enabled); } catch (error) { /* ignore */ }
    }
  }

  function apply() {
    if (checkbox) checkbox.checked = doubleClickEnabled();
    applyEye(eyeEnabled());
  }

  function open() {
    if (!panel) return;
    apply();
    panel.hidden = false;
  }

  function closePanel() {
    if (panel) panel.hidden = true;
  }

  if (toggle) {
    toggle.addEventListener('click', function (event) {
      event.stopPropagation();
      if (panel && !panel.hidden) closePanel();
      else open();
    });
  }
  if (close) close.addEventListener('click', closePanel);
  if (checkbox) {
    checkbox.addEventListener('change', function () {
      localStorage.setItem(DBLCLICK_KEY, checkbox.checked ? '1' : '0');
    });
  }
  if (eyeCheckbox) {
    eyeCheckbox.addEventListener('change', function () {
      localStorage.setItem(EYE_KEY, eyeCheckbox.checked ? '1' : '0');
      applyEye(eyeCheckbox.checked);
    });
  }
  document.addEventListener('click', function (event) {
    if (!panel || panel.hidden) return;
    if (event.target instanceof Element && (panel.contains(event.target) || (toggle && toggle.contains(event.target)))) return;
    closePanel();
  });
  document.addEventListener('keydown', function (event) {
    if (event.key === 'Escape') closePanel();
  });

  apply();
  window.llibraryDoubleClickNextEnabled = doubleClickEnabled;
})();
