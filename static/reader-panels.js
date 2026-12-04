(function () {
  const panels = {
    toc: document.getElementById('reader-toc'),
    bookmarks: document.getElementById('reader-bookmarks')
  };
  const toggles = {
    toc: document.getElementById('reader-toc-toggle'),
    bookmarks: document.getElementById('reader-bookmark-toggle')
  };
  const closeButtons = {
    toc: document.getElementById('reader-toc-close'),
    bookmarks: document.getElementById('reader-bookmarks-close')
  };

  function isOpen(name) {
    return !!(panels[name] && !panels[name].hidden);
  }

  function setOpen(name, open) {
    const panel = panels[name];
    if (!panel) return;
    panel.hidden = !open;
    const toggle = toggles[name];
    if (toggle) {
      toggle.classList.toggle('active', open);
      toggle.setAttribute('aria-expanded', open ? 'true' : 'false');
    }
    if (!open) return;
    if (name === 'toc' && typeof window.llibraryOnTocOpen === 'function') {
      try { window.llibraryOnTocOpen(); } catch (error) { /* ignore */ }
    }
    if (name === 'bookmarks' && typeof window.llibraryOnBookmarksOpen === 'function') {
      try { window.llibraryOnBookmarksOpen(); } catch (error) { /* ignore */ }
    }
  }

  function closeAll() {
    setOpen('toc', false);
    setOpen('bookmarks', false);
  }

  function toggle(name) {
    if (!panels[name]) return;
    const open = !isOpen(name);
    if (open) {
      const other = name === 'toc' ? 'bookmarks' : 'toc';
      setOpen(other, false);
    }
    setOpen(name, open);
  }

  Object.keys(toggles).forEach(function (name) {
    const toggleEl = toggles[name];
    if (toggleEl) {
      toggleEl.addEventListener('click', function (event) {
        event.stopPropagation();
        toggle(name);
      });
    }
    const closeEl = closeButtons[name];
    if (closeEl) {
      closeEl.addEventListener('click', function (event) {
        event.preventDefault();
        event.stopPropagation();
        setOpen(name, false);
      });
    }
    const toggle = toggles[name];
    if (toggle) toggle.setAttribute('aria-expanded', 'false');
  });

  document.addEventListener('click', function (event) {
    if (!(event.target instanceof Element)) return;
    if (event.target.closest('#reader-toc-toggle, #reader-bookmark-toggle')) return;
    if (event.target.closest('#reader-toc, #reader-bookmarks')) return;
    closeAll();
  });

  window.llibraryPanels = {
    closeAll: closeAll,
    toggle: toggle,
    isOpen: isOpen
  };
})();
