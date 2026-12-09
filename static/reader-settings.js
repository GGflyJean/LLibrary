(function () {
  const DBLCLICK_KEY = 'llibrary:dblclick-next';
  const EYE_COLOR_KEY = 'llibrary:eye-color';
  const LEGACY_EYE_KEY = 'llibrary:eye-protection';
  const PANEL_PALETTES = {
    green: { bg: '#c7edcc', panel: '#d7f0da', border: '#a9cdb0', text: '#22372a', accent: '#2b5d3a' },
    bean: { bg: '#cce8cf', panel: '#dcf0de', border: '#a9c9ae', text: '#25382a', accent: '#2f5f3c' },
    sepia: { bg: '#f3e9d2', panel: '#f7efdc', border: '#d9c9a8', text: '#3a3024', accent: '#7a5a2e' },
    warm: { bg: '#e8e4dc', panel: '#f0ece5', border: '#cfc8bb', text: '#2f2b26', accent: '#5a5146' },
    blue: { bg: '#dbe9f4', panel: '#e8f2fa', border: '#b3cde0', text: '#233241', accent: '#2f5b7a' }
  };

  const panel = document.getElementById('reader-settings');
  const toggle = document.getElementById('reader-settings-toggle');
  const close = document.getElementById('reader-settings-close');
  const checkbox = document.getElementById('reader-dblclick-toggle');
  const eyeSelect = document.getElementById('reader-eye-color');

  function doubleClickEnabled() {
    return localStorage.getItem(DBLCLICK_KEY) !== '0';
  }

  function eyeColor() {
    const stored = localStorage.getItem(EYE_COLOR_KEY);
    if (stored && (stored === 'off' || PANEL_PALETTES[stored])) return stored;
    if (localStorage.getItem(LEGACY_EYE_KEY) === '1') return 'green';
    return 'off';
  }

  function paletteFor(name) {
    return PANEL_PALETTES[name] || PANEL_PALETTES.green;
  }

  function applyEyeColor(name) {
    const enabled = name !== 'off';
    const palette = paletteFor(name);
    document.body.classList.toggle('reader-eye', enabled);
    document.body.dataset.eyeColor = enabled ? name : '';
    const root = document.documentElement;
    if (enabled) {
      root.style.setProperty('--eye-bg', palette.bg);
      root.style.setProperty('--eye-panel', palette.panel);
      root.style.setProperty('--eye-border', palette.border);
      root.style.setProperty('--eye-text', palette.text);
      root.style.setProperty('--eye-accent', palette.accent);
    } else {
      root.style.removeProperty('--eye-bg');
      root.style.removeProperty('--eye-panel');
      root.style.removeProperty('--eye-border');
      root.style.removeProperty('--eye-text');
      root.style.removeProperty('--eye-accent');
    }
    if (eyeSelect) eyeSelect.value = enabled ? name : 'off';
    if (typeof window.llibraryApplyEyeProtection === 'function') {
      try { window.llibraryApplyEyeProtection(enabled); } catch (error) { /* ignore */ }
    }
  }

  function apply() {
    if (checkbox) checkbox.checked = doubleClickEnabled();
    applyEyeColor(eyeColor());
  }

  function open() {
    if (!panel) return;
    apply();
    panel.hidden = false;
  }

  function closePanel() {
    if (panel) panel.hidden = true;
  }

  window.llibraryEyePalette = paletteFor;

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
  if (eyeSelect) {
    eyeSelect.addEventListener('change', function () {
      const value = eyeSelect.value || 'off';
      localStorage.setItem(EYE_COLOR_KEY, value);
      applyEyeColor(value);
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
