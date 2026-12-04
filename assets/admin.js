/* OnPaper · 后台交互
   删除确认 / Markdown 工具条 / 图片上传与拖拽 / 实时预览 / 本地草稿 / 快捷保存 */
(function () {
  'use strict';

  // 后台提示语跟随界面语言，避免英文界面里冒出中文
  var LANG = document.body && document.body.getAttribute('data-lang') === 'en' ? 'en' : 'zh';
  var T = {
    zh: {
      untitled: '未命名草稿',
      mdHint: '支持 Markdown',
      emptyBody: '正文是空的',
      tidying: '整理中…',
      tidied: '已整理',
      tidyFail: '整理失败',
      detecting: '识别粘贴内容…',
      converted: '已转为 Markdown',
      plainPasted: '已按纯文本粘贴',
      uploading: '上传中…',
      uploadFail: '上传失败',
      inserted: '已插入',
      files: '个文件',
      previewFail: '预览加载失败',
      previewOn: '预览',
      previewOff: '关闭预览',
      draftFound: '检测到未保存的本地草稿',
      restore: '恢复',
      discard: '丢弃',
      chars: '字',
      uploadFailAlert: '上传失败，请确认文件类型与大小',
      copied: '已复制',
      boldPh: '加粗文字',
      italicPh: '斜体',
      linkPh: '链接文字'
    },
    en: {
      untitled: 'Untitled draft',
      mdHint: 'Markdown',
      emptyBody: 'The body is empty',
      tidying: 'Tidying…',
      tidied: 'Tidied',
      tidyFail: 'Tidy failed',
      detecting: 'Reading pasted content…',
      converted: 'Converted to Markdown',
      plainPasted: 'Pasted as plain text',
      uploading: 'Uploading…',
      uploadFail: 'Upload failed',
      inserted: 'Inserted',
      files: 'files',
      previewFail: 'Preview failed',
      previewOn: 'Preview',
      previewOff: 'Close preview',
      draftFound: 'Unsaved local draft',
      restore: 'Restore',
      discard: 'Discard',
      chars: 'chars',
      uploadFailAlert: 'Upload failed. Check the file type and size.',
      copied: 'Copied',
      boldPh: 'bold text',
      italicPh: 'italic',
      linkPh: 'link text'
    }
  }[LANG];

  /* ---------------- CSRF ---------------- */
  // op_csrf 故意不是 HttpOnly：双重提交模式下前端要把它回传给服务端。
  // 自定义头跨域表单无法伪造，比表单字段更严一层。
  function csrfToken() {
    var m = document.cookie.match(/(?:^|;\s*)op_csrf=([^;]+)/);
    return m ? decodeURIComponent(m[1]) : '';
  }

  /* 智能识别：把任意富文本交给服务端整理成 Markdown */
  function smartRequest(payload) {
    return fetch('/admin/import/format', {
      method: 'POST',
      credentials: 'same-origin',
      headers: {
        'Content-Type': 'application/x-www-form-urlencoded;charset=UTF-8',
        'X-CSRF-Token': csrfToken()
      },
      body: '_csrf=' + encodeURIComponent(csrfToken()) + '&text=' + encodeURIComponent(payload)
    }).then(function (res) {
      return res.json().then(function (json) {
        if (!res.ok) throw new Error(json.error || '整理失败');
        return json;
      });
    });
  }

  /* ---------------- 危险操作二次确认 ---------------- */
  Array.prototype.forEach.call(document.querySelectorAll('form[data-confirm]'), function (form) {
    form.addEventListener('submit', function (e) {
      if (!window.confirm(form.getAttribute('data-confirm'))) {
        e.preventDefault();
      }
    });
  });

  /* ---------------- 表单离开提醒 ---------------- */
  var dirty = false;
  window.addEventListener('beforeunload', function (e) {
    if (!dirty) return;
    e.preventDefault();
    e.returnValue = '';
  });

  /* ---------------- 编辑器 ---------------- */
  var textarea = document.getElementById('content');
  if (!textarea) {
    initMisc();
    return;
  }

  var hint = document.querySelector('[data-hint]');
  var form = document.getElementById('post-form');
  var main = document.querySelector('.editor-main');
  var split = document.querySelector('.editor-split');
  var preview = document.querySelector('.editor-preview');
  var titleInput = document.querySelector('.title-input');

  function fillIfEmpty(selector, value) {
    if (!value) return;
    var el = document.querySelector(selector);
    if (el && !el.value.trim()) el.value = value;
  }

  function fillMeta(json) {
    if (titleInput && !titleInput.value.trim() && json.title && json.title !== T.untitled) {
      titleInput.value = json.title;
    }
    fillIfEmpty('input[name="tags"]', json.tags);
    fillIfEmpty('textarea[name="excerpt"]', json.excerpt);
    fillIfEmpty('input[name="lead"]', json.lead);
  }

  function setHint(text, reset) {
    if (!hint) return;
    hint.textContent = text;
    if (reset) {
      setTimeout(function () {
        hint.textContent = T.mdHint;
      }, 2200);
    }
  }

  function surround(before, after, placeholder) {
    var start = textarea.selectionStart;
    var end = textarea.selectionEnd;
    var selected = textarea.value.slice(start, end) || placeholder || '';
    textarea.value =
      textarea.value.slice(0, start) + before + selected + after + textarea.value.slice(end);
    textarea.selectionStart = start + before.length;
    textarea.selectionEnd = start + before.length + selected.length;
    textarea.focus();
    onEdit();
  }

  function insertLine(prefix) {
    var start = textarea.selectionStart;
    var lineStart = textarea.value.lastIndexOf('\n', start - 1) + 1;
    textarea.value = textarea.value.slice(0, lineStart) + prefix + textarea.value.slice(lineStart);
    textarea.selectionStart = textarea.selectionEnd = start + prefix.length;
    textarea.focus();
    onEdit();
  }

  var actions = {
    h2: function () {
      insertLine('## ');
    },
    h3: function () {
      insertLine('### ');
    },
    bold: function () {
      surround('**', '**', T.boldPh);
    },
    italic: function () {
      surround('*', '*', T.italicPh);
    },
    link: function () {
      surround('[', '](https://)', T.linkPh);
    },
    quote: function () {
      insertLine('> ');
    },
    code: function () {
      surround('\n```\n', '\n```\n', 'code');
    },
    list: function () {
      insertLine('- ');
    },
    hr: function () {
      surround('\n---\n', '', '');
    }
  };

  var toolbar = document.querySelector('.editor-toolbar');
  if (toolbar) {
    toolbar.addEventListener('click', function (e) {
      var btn = e.target.closest('button[data-md]');
      if (btn) {
        var action = actions[btn.getAttribute('data-md')];
        if (action) action();
      }
    });
  }

  /* ---------------- 智能整理 / 富文本粘贴 ---------------- */
  function replaceAll(text) {
    textarea.focus();
    textarea.select();
    var ok = false;
    try {
      ok = document.execCommand('insertText', false, text);
    } catch (err) {
      ok = false;
    }
    if (!ok) textarea.value = text;
    textarea.selectionStart = textarea.selectionEnd = 0;
    onEdit();
  }

  function insertAt(text, start, end) {
    textarea.focus();
    textarea.setSelectionRange(start, end);
    var ok = false;
    try {
      ok = document.execCommand('insertText', false, text);
    } catch (err) {
      ok = false;
    }
    if (!ok) {
      textarea.value = textarea.value.slice(0, start) + text + textarea.value.slice(end);
      textarea.selectionStart = textarea.selectionEnd = start + text.length;
    }
    onEdit();
  }

  var smartBtn = document.querySelector('[data-smart]');
  if (smartBtn) {
    smartBtn.addEventListener('click', function () {
      if (!textarea.value.trim()) {
        setHint(T.emptyBody, true);
        return;
      }
      setHint(T.tidying);
      smartRequest(textarea.value)
        .then(function (json) {
          replaceAll(json.markdown);
          fillMeta(json);
          setHint(T.tidied + ' · ' + json.format, true);
        })
        .catch(function (err) {
          setHint(err.message || T.tidyFail, true);
        });
    });
  }

  // 粘贴富文本时在服务端转成 Markdown；纯文本保持浏览器原生粘贴（更快、可撤销）
  textarea.addEventListener('paste', function (e) {
    if (e.shiftKey || !e.clipboardData) return;
    var html = e.clipboardData.getData('text/html');
    var plain = e.clipboardData.getData('text/plain');
    if (!html || !/<(p|div|section|img|h[1-6]|ul|ol|table|br|span|strong|em|blockquote)\b/i.test(html)) {
      return;
    }
    e.preventDefault();
    var start = textarea.selectionStart;
    var end = textarea.selectionEnd;
    setHint(T.detecting);
    smartRequest(html)
      .then(function (json) {
        insertAt(json.markdown, start, end);
        fillMeta(json);
        setHint(T.converted + ' · ' + json.format, true);
      })
      .catch(function () {
        insertAt(plain || '', start, end);
        setHint(T.plainPasted, true);
      });
  });

  /* ---------------- 上传 ---------------- */
  function uploadFile(file) {
    var data = new FormData();
    data.append('_csrf', csrfToken());
    data.append('file', file);
    setHint(T.uploading);
    return fetch('/admin/upload', {
      method: 'POST',
      body: data,
      credentials: 'same-origin',
      headers: { 'X-CSRF-Token': csrfToken() }
    })
      .then(function (res) {
        return res.json().then(function (json) {
          if (!res.ok) throw new Error(json.error || '上传失败');
          return json;
        });
      });
  }

  function insertMedia(file, item) {
    var name = (file && file.name) || '';
    var isVideo = /^video\//.test(item.mime || '');
    var label = name.replace(/\.[^.]+$/, '').replace(/[\[\]]/g, '') || '';
    if (isVideo) {
      surround('\n![' + label + '](' + item.url + ')\n', '', '');
    } else {
      surround('\n![' + label + '](' + item.url + ')\n', '', '');
    }
  }

  var uploadInput = document.querySelector('[data-upload]');
  if (uploadInput) {
    uploadInput.addEventListener('change', function () {
      var files = uploadInput.files;
      if (!files || !files.length) return;
      var list = Array.prototype.slice.call(files);
      list.reduce(function (chain, file) {
        return chain.then(function () {
          return uploadFile(file)
            .then(function (json) {
              var item = (json.files && json.files[0]) || { url: json.url };
              insertMedia(file, item);
              setHint(T.inserted + ' ' + list.length + ' ' + T.files, true);
            })
            .catch(function (err) {
              setHint(err.message || T.uploadFail, true);
            });
        });
      }, Promise.resolve()).then(function () {
        uploadInput.value = '';
      });
    });
  }

  if (main && textarea) {
    ['dragenter', 'dragover'].forEach(function (evt) {
      main.addEventListener(evt, function (e) {
        if (!e.dataTransfer || Array.prototype.indexOf.call(e.dataTransfer.types, 'Files') < 0) return;
        e.preventDefault();
        main.classList.add('is-dragover');
      });
    });
    ['dragleave', 'drop'].forEach(function (evt) {
      main.addEventListener(evt, function () {
        main.classList.remove('is-dragover');
      });
    });
    main.addEventListener('drop', function (e) {
      if (!e.dataTransfer || !e.dataTransfer.files.length) return;
      e.preventDefault();
      var files = Array.prototype.slice.call(e.dataTransfer.files);
      files.reduce(function (chain, file) {
        return chain.then(function () {
          return uploadFile(file)
            .then(function (json) {
              insertMedia(file, (json.files && json.files[0]) || { url: json.url });
              setHint(T.inserted, true);
            })
            .catch(function (err) {
              setHint(err.message || T.uploadFail, true);
            });
        });
      }, Promise.resolve());
    });
  }

  /* ---------------- 实时预览 ---------------- */
  var previewTimer = null;
  var previewSeq = 0;
  var previewCtl = null;
  var lastPreviewed = null;
  function renderPreview() {
    if (!preview || !split || !split.classList.contains('is-preview')) return;
    var value = textarea.value;
    if (value === lastPreviewed) return;
    lastPreviewed = value;
    var seq = ++previewSeq;
    if (previewCtl) previewCtl.abort();
    previewCtl = typeof AbortController === 'function' ? new AbortController() : null;
    fetch('/admin/preview', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded;charset=UTF-8' },
      body: '_csrf=' + encodeURIComponent(csrfToken()) + '&content=' + encodeURIComponent(value),
      signal: previewCtl ? previewCtl.signal : undefined
    })
      .then(function (res) {
        return res.json();
      })
      .then(function (json) {
        if (seq !== previewSeq) return;
        preview.innerHTML = '<div class="prose">' + (json.html || '') + '</div>';
      })
      .catch(function (err) {
        if (err && err.name === 'AbortError') return;
        if (seq === previewSeq) preview.innerHTML = '<p class="side-hint">' + T.previewFail + '</p>';
      });
  }

  var previewBtn = document.querySelector('[data-preview-toggle]');
  if (previewBtn && split) {
    previewBtn.addEventListener('click', function () {
      var on = split.classList.toggle('is-preview');
      if (!on) split.classList.add('is-single');
      else split.classList.remove('is-single');
      previewBtn.setAttribute('aria-pressed', on ? 'true' : 'false');
      previewBtn.textContent = on ? T.previewOff : T.previewOn;
      if (on) {
        lastPreviewed = null;
        renderPreview();
      }
    });
  }

  /* ---------------- 本地草稿 ---------------- */
  var draftKey = 'op-draft:' + (form ? form.querySelector('input[name="id"]').value || 'new' : 'new');
  var store = null;
  try {
    store = window.localStorage;
  } catch (e) {
    store = null;
  }

  function snapshot() {
    return {
      title: titleInput ? titleInput.value : '',
      content: textarea.value,
      savedAt: Date.now()
    };
  }

  var saveTimer = null;
  function onEdit() {
    dirty = true;
    renderPreviewDebounced();
    if (!store) return;
    clearTimeout(saveTimer);
    saveTimer = setTimeout(function () {
      try {
        store.setItem(draftKey, JSON.stringify(snapshot()));
      } catch (e) {
        /* 超配额时忽略 */
      }
    }, 900);
  }

  function renderPreviewDebounced() {
    if (!split || !split.classList.contains('is-preview')) return;
    clearTimeout(previewTimer);
    previewTimer = setTimeout(renderPreview, 420);
  }

  // 回填未保存的本地草稿
  if (store) {
    var raw = null;
    try {
      raw = store.getItem(draftKey);
    } catch (e) {
      raw = null;
    }
    if (raw) {
      try {
        var saved = JSON.parse(raw);
        var sameTitle = (saved.title || '') === (titleInput ? titleInput.value : '');
        if (saved.content && saved.content !== textarea.value && sameTitle) {
          var bar = document.createElement('div');
          bar.className = 'notice';
          bar.innerHTML =
            T.draftFound + ' <button type="button" class="link-btn" data-restore>' + T.restore + '</button> · <button type="button" class="link-btn" data-discard>' + T.discard + '</button>';
          main.insertBefore(bar, main.firstChild);
          bar.querySelector('[data-restore]').addEventListener('click', function () {
            textarea.value = saved.content;
            onEdit();
            bar.remove();
          });
          bar.querySelector('[data-discard]').addEventListener('click', function () {
            try {
              store.removeItem(draftKey);
            } catch (e) {
              /* 忽略 */
            }
            bar.remove();
          });
        }
      } catch (e) {
        /* 损坏的草稿直接忽略 */
      }
    }
  }

  textarea.addEventListener('input', onEdit);
  if (titleInput) titleInput.addEventListener('input', onEdit);

  if (form) {
    form.addEventListener('submit', function () {
      dirty = false;
      try {
        if (store) store.removeItem(draftKey);
      } catch (e) {
        /* 忽略 */
      }
    });
  }

  // Ctrl/Cmd + S 保存
  document.addEventListener('keydown', function (e) {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
      if (form) {
        e.preventDefault();
        dirty = false;
        form.submit();
      }
    }
  });

  // Tab 在编辑区内插入两个空格而不是切换焦点
  textarea.addEventListener('keydown', function (e) {
    if (e.key === 'Tab') {
      e.preventDefault();
      surround('  ', '', '');
    }
  });

  /* ---------------- 字数统计 ---------------- */
  var countQueued = false;
  function updateCount() {
    countQueued = false;
    var chars = textarea.value.replace(/\s/g, '').length;
    var el = document.querySelector('[data-count]');
    if (el) el.textContent = chars + ' ' + T.chars;
  }
  function scheduleCount() {
    if (countQueued) return;
    countQueued = true;
    if (typeof requestAnimationFrame === 'function') requestAnimationFrame(updateCount);
    else setTimeout(updateCount, 16);
  }
  textarea.addEventListener('input', scheduleCount);
  updateCount();

  initMisc();

  /* ---------------- 杂项：媒体库 / 备份 ---------------- */
  // 语言下拉：侧栏有 overflow + backdrop-filter，会把绝对定位的浮层裁成半截。
  // 展开时把浮层临时挂到 <body>，用 position:fixed 按触发按钮位置定位并夹在视口内，
  // 关闭时再放回去。这样不受父级裁剪或层叠上下文影响。
  function initLangMenu() {
    Array.prototype.forEach.call(document.querySelectorAll('.admin-lang'), function (det) {
      var list = det.querySelector('.admin-lang-list');
      var sum = det.querySelector('summary');
      if (!list || !sum) return;
      var home = list.parentNode;
      var open = false;

      function place() {
        if (!open) return;
        var r = sum.getBoundingClientRect();
        var vw = window.innerWidth || document.documentElement.clientWidth;
        var vh = window.innerHeight || document.documentElement.clientHeight;
        list.style.minWidth = '152px';
        // 先按向下展开量高度
        list.style.top = (r.bottom + 6) + 'px';
        list.style.bottom = 'auto';
        var lr = list.getBoundingClientRect();
        // 优先与触发按钮右对齐；窄屏下这颗按钮常贴在导航条最右，
        // 右对齐会把 152px 的菜单压到内容区上方并盖住「写新文章」，
        // 所以窄屏改成靠视口右侧展开，视觉上更自然也不挡操作。
        var left;
        if (vw <= 860) {
          left = vw - 8 - lr.width;
        } else {
          left = r.right - lr.width;
          if (left < 8) left = 8;
        }
        if (left + lr.width > vw - 8) left = vw - 8 - lr.width;
        list.style.left = left + 'px';
        list.style.right = 'auto';
        if (r.bottom + 6 + lr.height > vh - 8 && r.top - 6 - lr.height > 8) {
          list.style.top = 'auto';
          list.style.bottom = (vh - r.top + 6) + 'px';
        }
      }
      function onDocClick(e) {
        if (!list.contains(e.target) && !sum.contains(e.target)) {
          det.open = false;
          closeMenu();
        }
      }
      function openMenu() {
        if (open) return;
        open = true;
        document.body.appendChild(list);
        list.classList.add('admin-lang-list--floating');
        place();
        setTimeout(function () { document.addEventListener('click', onDocClick); }, 0);
      }
      function closeMenu() {
        if (!open) return;
        open = false;
        document.removeEventListener('click', onDocClick);
        home.appendChild(list);
        list.classList.remove('admin-lang-list--floating');
        list.removeAttribute('style');
      }
      det.addEventListener('toggle', function () {
        if (det.open) openMenu(); else closeMenu();
      });
      window.addEventListener('resize', place);
      window.addEventListener('scroll', place, true);
    });
  }

  function initMisc() {
    initUpdatePanel();
    initTrackingPanel();
    // 统计页的柱状图：CSP 的 style-src 'self' 禁止内联 style，
    // 高度用 data 属性传递，在这里统一写进 element.style。
    Array.prototype.forEach.call(document.querySelectorAll('.view-bar[data-h]'), function (bar) {
      var h = parseInt(bar.getAttribute('data-h'), 10);
      if (isFinite(h)) bar.style.height = Math.max(0, Math.min(100, h)) + '%';
    });
    initLangMenu();
    // 媒体库：批量上传后刷新
    var mediaInput = document.getElementById('media-upload');
    if (mediaInput) {
      mediaInput.addEventListener('change', function () {
        var files = Array.prototype.slice.call(mediaInput.files || []);
        if (!files.length) return;
        mediaInput.disabled = true;
        var done = 0;
        files.reduce(function (chain, file) {
          return chain.then(function () {
            return uploadFile(file)
              .then(function () {
                done += 1;
              })
              .catch(function () {
                /* 单个失败不阻断其它文件 */
              });
          });
        }, Promise.resolve()).then(function () {
          if (done > 0) window.location.reload();
          else {
            mediaInput.disabled = false;
            window.alert(T.uploadFailAlert);
          }
        });
      });
    }

    // 媒体库复制链接
    Array.prototype.forEach.call(document.querySelectorAll('[data-copy]'), function (btn) {
      btn.addEventListener('click', function () {
        var text = btn.getAttribute('data-copy');
        var done = function () {
          var old = btn.textContent;
          btn.textContent = T.copied;
          setTimeout(function () {
            btn.textContent = old;
          }, 1500);
        };
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(text).then(done, done);
        } else {
          done();
        }
      });
    });

    // 备份文件选择
    var zone = document.querySelector('.dropzone');
    var fileInput = zone ? zone.querySelector('input[type="file"]') : null;
    if (zone && fileInput) {
      var nameEl = zone.querySelector('.dropzone-file');
      var showName = function () {
        if (fileInput.files && fileInput.files.length) {
          if (nameEl) nameEl.textContent = fileInput.files[0].name;
          zone.classList.add('has-file');
        }
      };
      fileInput.addEventListener('change', showName);
      ['dragenter', 'dragover'].forEach(function (evt) {
        zone.addEventListener(evt, function (e) {
          e.preventDefault();
          zone.classList.add('is-dragover');
        });
      });
      ['dragleave', 'drop'].forEach(function (evt) {
        zone.addEventListener(evt, function () {
          zone.classList.remove('is-dragover');
        });
      });
      zone.addEventListener('drop', function (e) {
        if (!e.dataTransfer || !e.dataTransfer.files.length) return;
        e.preventDefault();
        fileInput.files = e.dataTransfer.files;
        showName();
      });
    }

    // 智能导入页：粘贴富文本就地转 Markdown；Ctrl/⌘ + Enter 直接识别
    var importArea = document.querySelector('.import-textarea');
    if (importArea) {
      var importForm = importArea.closest('form');
      var importStart = 0;
      var importEnd = 0;
      importArea.addEventListener('paste', function (e) {
        if (e.shiftKey || !e.clipboardData) return;
        var html = e.clipboardData.getData('text/html');
        if (!html || !/<(p|div|section|img|h[1-6]|ul|ol|table|br|span|strong|em|blockquote)\b/i.test(html)) {
          return;
        }
        e.preventDefault();
        importStart = importArea.selectionStart;
        importEnd = importArea.selectionEnd;
        smartRequest(html)
          .then(function (json) {
            importArea.focus();
            importArea.setSelectionRange(importStart, importEnd);
            var ok = false;
            try {
              ok = document.execCommand('insertText', false, json.markdown);
            } catch (err) {
              ok = false;
            }
            if (!ok) {
              importArea.value =
                importArea.value.slice(0, importStart) + json.markdown + importArea.value.slice(importEnd);
            }
          })
          .catch(function () {
            importArea.focus();
            importArea.setSelectionRange(importStart, importEnd);
            try {
              document.execCommand('insertText', false, e.clipboardData.getData('text/plain'));
            } catch (err) {
              /* 原生粘贴已阻止，退回插入纯文本 */
            }
          });
      });
      importArea.addEventListener('keydown', function (e) {
        if ((e.metaKey || e.ctrlKey) && e.key === 'Enter' && importForm) {
          e.preventDefault();
          if (importForm.requestSubmit) importForm.requestSubmit();
          else importForm.submit();
        }
      });
    }
  }

  /* ---------------- 统计页：Umami 跟踪代码一键设置 ----------------
     必须挂在 initMisc() 里：统计页没有编辑器 #content，独立代码块会被提前 return 跳过。 */
  function initTrackingPanel() {
    var input = document.getElementById('tracking-code');
    if (!input) return;
    var example = document.getElementById('tracking-example');
    var disable = document.getElementById('tracking-disable');
    var SAMPLE = '<script defer src="https://umami.520613.xyz/script.js" data-website-id="e5ae59b9-bfc1-4933-9abe-839c1e7d72fb"></script>';
    if (example) example.addEventListener('click', function () {
      input.value = SAMPLE;
      input.focus();
    });
    if (disable) disable.addEventListener('click', function () {
      input.value = '';
      if (input.form && input.form.requestSubmit) input.form.requestSubmit();
      else if (input.form) input.form.submit();
    });
  }

  /* ---------------- 程序更新（设置页） ----------------
     文案全部由服务端经 t() 写进 data-*，避免英文界面漏出中文。
     必须放在 initMisc() 里调用：非编辑器页在前面就 return 了，
     独立代码块永远执行不到（v0.4.12 三个按钮点击无反应的根因）。 */
  function initUpdatePanel() {
  var updatePanel = document.getElementById('update-panel');
  if (updatePanel) {
    var labels = document.getElementById('update-i18n');
    function u(key) {
      return labels ? labels.getAttribute('data-' + key) || '' : '';
    }
    var msg = document.getElementById('update-msg');
    var checkBtn = document.getElementById('update-check');
    var downloadBtn = document.getElementById('update-download');
    var installBtn = document.getElementById('update-install');
    var rollbackBtn = document.getElementById('update-rollback');
    var discardBtn = document.getElementById('update-discard');
    var uploadForm = document.getElementById('update-upload-form');
    var foundVersion = '';

    function say(text, ok) {
      if (!msg) return;
      msg.textContent = text;
      msg.className = 'notice ' + (ok ? 'ok' : 'error');
      msg.hidden = false;
    }
    function readJson(res) {
      return res.json().then(function (j) {
        if (!res.ok) throw new Error(j.error || u('fail'));
        return j;
      });
    }
    function post(path, extra) {
      var body = '_csrf=' + encodeURIComponent(csrfToken());
      if (extra) body += '&' + extra;
      return fetch(path, {
        method: 'POST',
        credentials: 'same-origin',
        headers: {
          'Content-Type': 'application/x-www-form-urlencoded;charset=UTF-8',
          'X-CSRF-Token': csrfToken()
        },
        body: body
      }).then(readJson);
    }
    function busy(btn, on, restore) {
      if (!btn) return;
      if (on) {
        btn.setAttribute('data-restore', btn.textContent);
        btn.textContent = btn.getAttribute('data-busy') || btn.textContent;
        btn.disabled = true;
      } else {
        btn.textContent = restore || btn.getAttribute('data-restore') || btn.textContent;
        btn.disabled = false;
      }
    }
    function reloadSoon() {
      window.setTimeout(function () { window.location.reload(); }, 600);
    }

    if (checkBtn) checkBtn.addEventListener('click', function () {
      var btn = this;
      busy(btn, true);
      fetch('/admin/settings/update/check', {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'X-CSRF-Token': csrfToken() }
      }).then(readJson).then(function (j) {
        foundVersion = j.version;
        say(j.newer ? u('new') + ' v' + j.version : u('latest'), true);
        if (downloadBtn) downloadBtn.disabled = !j.newer;
      }).catch(function (err) {
        say(err.message, false);
      }).then(function () { busy(btn, false); });
    });

    if (downloadBtn) downloadBtn.addEventListener('click', function () {
      if (!foundVersion) return;
      var btn = this;
      busy(btn, true);
      post('/admin/settings/update/download', 'version=' + encodeURIComponent(foundVersion))
        .then(function () { say(u('saved'), true); reloadSoon(); })
        .catch(function (err) { say(err.message, false); busy(btn, false); });
    });

    if (uploadForm) uploadForm.addEventListener('submit', function (e) {
      e.preventDefault();
      var btn = this.querySelector('button[type="submit"]');
      var data = new FormData(this);
      busy(btn, true);
      fetch('/admin/settings/update/upload', {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'X-CSRF-Token': csrfToken() },
        body: data
      }).then(readJson).then(function () {
        say(u('saved'), true);
        reloadSoon();
      }).catch(function (err) {
        say(err.message, false);
        busy(btn, false, btn.getAttribute('data-label'));
      });
    });

    if (installBtn) installBtn.addEventListener('click', function () {
      if (!window.confirm(u('confirm-install'))) return;
      var btn = this;
      busy(btn, true);
      post('/admin/settings/update/install').then(function () {
        say(u('ok'), true);
        reloadSoon();
      }).catch(function (err) { say(err.message, false); busy(btn, false); });
    });

    if (rollbackBtn) rollbackBtn.addEventListener('click', function () {
      if (!window.confirm(u('confirm-rollback'))) return;
      var btn = this;
      busy(btn, true);
      post('/admin/settings/update/rollback').then(function () {
        say(u('ok'), true);
        reloadSoon();
      }).catch(function (err) { say(err.message, false); busy(btn, false); });
    });

    if (discardBtn) discardBtn.addEventListener('click', function () {
      post('/admin/settings/update/discard').then(reloadSoon)
        .catch(function (err) { say(err.message, false); });
    });
  }
  }
})();
