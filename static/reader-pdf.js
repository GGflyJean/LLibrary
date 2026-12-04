(function () {
  const reader = document.getElementById('pdf-reader');
  if (!reader || !window.pdfjsLib) return;
  const url = reader.dataset.url;
  const fileId = Number(document.body.dataset.fileId) || 0;
  const status = document.getElementById('pdf-status');
  const wrap = document.getElementById('pdf-canvas-wrap');
  const pageInput = document.getElementById('pdf-page');
  const pagesLabel = document.getElementById('pdf-pages');
  const prev = document.getElementById('pdf-prev');
  const next = document.getElementById('pdf-next');
  const jump = document.getElementById('pdf-jump');
  const zoomOut = document.getElementById('pdf-zoom-out');
  const zoomIn = document.getElementById('pdf-zoom-in');
  const zoomValue = document.getElementById('pdf-zoom-value');
  const fit = document.getElementById('pdf-fit');
  const tocPanel = document.getElementById('reader-toc');
  const tocList = document.getElementById('reader-toc-list');

  pdfjsLib.GlobalWorkerOptions.workerSrc = '/static/pdfjs/pdf.worker.min.js';

  let pdfDoc = null;
  let currentPage = 1;
  let scale = 1;
  let fitWidth = true;
  let renderTask = null;
  let cleaned = false;
  let tocLinks = [];
  let tocCurrentLink = null;

  window.__llibraryCleanup = function () {
    if (cleaned) return;
    cleaned = true;
    if (renderTask) {
      try { renderTask.cancel(); } catch (error) { /* ignore */ }
      renderTask = null;
    }
    try { if (pdfDoc) pdfDoc.destroy(); } catch (error) { /* ignore */ }
    try { if (loadingTask) loadingTask.destroy(); } catch (error) { /* ignore */ }
    wrap.replaceChildren();
  };

  const loadingTask = pdfjsLib.getDocument({
    url: url,
    cMapUrl: '/static/pdfjs/cmaps/',
    cMapPacked: true,
    standardFontDataUrl: '/static/pdfjs/standard_fonts/',
    disableAutoFetch: true,
    rangeChunkSize: 65536
  });

  loadingTask.promise
    .then(async function (doc) {
      pdfDoc = doc;
      pageInput.max = String(doc.numPages);
      pagesLabel.textContent = String(doc.numPages);
      status.style.display = 'none';
      let startPage = 1;
      if (window.llibraryProgress) {
        const progress = await window.llibraryProgress.load();
        if (progress) {
          if (progress.format === 'pdf' && Number(progress.locator) >= 1) {
            startPage = Number(progress.locator);
          } else if (progress.percent > 0) {
            startPage = Math.round(progress.percent * doc.numPages);
          }
        }
      }
      await renderPage(startPage);
      await loadOutline();
    })
    .catch(function (error) {
      status.textContent = 'PDF 加载失败：' + (error && error.message ? error.message : error);
    });

  async function renderPage(number) {
    if (!pdfDoc) return;
    const target = Math.max(1, Math.min(pdfDoc.numPages, Number(number) || 1));
    if (renderTask) {
      try { renderTask.cancel(); } catch (error) { /* ignore */ }
      renderTask = null;
    }
    const page = await pdfDoc.getPage(target);
    const available = Math.max(200, reader.clientWidth - 32);
    const base = page.getViewport({ scale: 1 });
    const useScale = fitWidth ? available / base.width : scale;
    const viewport = page.getViewport({ scale: useScale });
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const canvas = document.createElement('canvas');
    canvas.className = 'pdf-canvas';
    canvas.width = Math.floor(viewport.width * dpr);
    canvas.height = Math.floor(viewport.height * dpr);
    canvas.style.width = viewport.width + 'px';
    canvas.style.height = viewport.height + 'px';
    wrap.replaceChildren(canvas);
    const context = canvas.getContext('2d');
    context.setTransform(dpr, 0, 0, dpr, 0, 0);
    const task = page.render({ canvasContext: context, viewport: viewport });
    renderTask = task;
    try {
      await task.promise;
    } catch (error) {
      if (error && error.name !== 'RenderingCancelledException') {
        console.error(error);
      }
    }
    renderTask = null;
    currentPage = target;
    pageInput.value = String(target);
    scale = useScale;
    zoomValue.textContent = Math.round(useScale * 100) + '%';
    reader.scrollTop = 0;
    updateTocActive();
    if (window.llibraryProgress) {
      window.llibraryProgress.save('pdf', String(target), target / pdfDoc.numPages);
    }
  }

  function goTo(number) {
    renderPage(number).catch(function (error) { console.error(error); });
  }

  prev.addEventListener('click', function () { goTo(currentPage - 1); });
  next.addEventListener('click', function () { goTo(currentPage + 1); });

  function dblclickNextEnabled() {
    const fn = window.llibraryDoubleClickNextEnabled;
    if (typeof fn === 'function') return fn();
    return localStorage.getItem('llibrary:dblclick-next') !== '0';
  }
  reader.addEventListener('dblclick', function () {
    if (dblclickNextEnabled() && pdfDoc) goTo(currentPage + 1);
  });

  let touchStartX = 0;
  let touchStartY = 0;
  let touchTracking = false;
  reader.addEventListener('touchstart', function (event) {
    if (event.touches.length !== 1) { touchTracking = false; return; }
    const touch = event.touches[0];
    touchStartX = touch.clientX;
    touchStartY = touch.clientY;
    touchTracking = true;
  }, { passive: true });
  reader.addEventListener('touchend', function (event) {
    if (!touchTracking) return;
    touchTracking = false;
    const touch = event.changedTouches[0];
    if (!touch) return;
    const dx = touch.clientX - touchStartX;
    const dy = touch.clientY - touchStartY;
    if (Math.abs(dx) < 50 || Math.abs(dx) < Math.abs(dy) * 1.5) return;
    goTo(currentPage + (dx < 0 ? 1 : -1));
  }, { passive: true });
  jump.addEventListener('click', function () { goTo(Number(pageInput.value) || 1); });
  pageInput.addEventListener('keydown', function (event) {
    if (event.key === 'Enter') goTo(Number(pageInput.value) || 1);
  });
  zoomOut.addEventListener('click', function () {
    fitWidth = false;
    scale = Math.max(0.4, scale / 1.2);
    goTo(currentPage);
  });
  zoomIn.addEventListener('click', function () {
    fitWidth = false;
    scale = Math.min(4, scale * 1.2);
    goTo(currentPage);
  });
  fit.addEventListener('click', function () {
    fitWidth = true;
    goTo(currentPage);
  });

  let resizeTimer = null;
  window.addEventListener('resize', function () {
    if (!fitWidth) return;
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(function () { goTo(currentPage); }, 200);
  });

  function updateTocActive() {
    tocCurrentLink = null;
    let bestPage = 0;
    tocLinks.forEach(function (link) {
      link.classList.remove('active');
      const page = Number(link.dataset.page) || 0;
      if (page > 0 && page <= currentPage && page >= bestPage) {
        if (page > bestPage) tocCurrentLink = link;
        bestPage = page;
      }
    });
    if (tocCurrentLink) tocCurrentLink.classList.add('active');
  }

  function scrollToCurrentToc() {
    updateTocActive();
    if (tocCurrentLink) {
      try { tocCurrentLink.scrollIntoView({ block: 'center' }); } catch (error) { /* ignore */ }
    }
  }

  window.llibraryOnTocOpen = scrollToCurrentToc;

  async function loadOutline() {
    try {
      const outline = await pdfDoc.getOutline();
      tocList.replaceChildren();
      tocLinks = [];
      tocCurrentLink = null;
      if (!outline || !outline.length) {
        tocList.textContent = '此 PDF 没有目录';
        return;
      }
      tocList.appendChild(await buildOutline(outline));
      updateTocActive();
      if (tocPanel && !tocPanel.hidden) scrollToCurrentToc();
    } catch (error) {
      tocList.textContent = '目录加载失败';
    }
  }

  async function buildOutline(items) {
    const list = document.createElement('ul');
    for (const item of items) {
      const li = document.createElement('li');
      const link = document.createElement('a');
      link.href = '#';
      link.textContent = item.title || '未命名章节';
      const page = await destToPage(item.dest);
      link.dataset.page = String(page);
      tocLinks.push(link);
      link.addEventListener('click', function (event) {
        event.preventDefault();
        goTo(page);
        if (window.llibraryPanels) window.llibraryPanels.closeAll();
        else if (tocPanel) tocPanel.hidden = true;
      });
      li.appendChild(link);
      if (item.items && item.items.length) {
        li.appendChild(await buildOutline(item.items));
      }
      list.appendChild(li);
    }
    return list;
  }

  async function destToPage(dest) {
    if (!dest) return 1;
    try {
      const explicit = typeof dest === 'string' ? await pdfDoc.getDestination(dest) : dest;
      if (!explicit || !explicit[0]) return 1;
      const index = await pdfDoc.getPageIndex(explicit[0]);
      return index + 1;
    } catch (error) {
      return 1;
    }
  }

  window.llibraryCurrentLocation = function () {
    if (!pdfDoc) return null;
    return {
      file_id: fileId,
      format: 'pdf',
      locator: String(currentPage),
      percent: currentPage / pdfDoc.numPages
    };
  };
  window.llibraryJumpTo = function (bookmark) {
    if (!pdfDoc || !bookmark) return;
    let target = 0;
    if (bookmark.format === 'pdf' && Number(bookmark.locator) >= 1) {
      target = Number(bookmark.locator);
    } else if (Number(bookmark.percent) > 0) {
      target = Math.round(Number(bookmark.percent) * pdfDoc.numPages);
    }
    if (target > 0) goTo(target);
  };
})();
