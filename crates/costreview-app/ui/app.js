/* ==========================================================================
   主屏渲染层 · 成本预算复算系统（task 42：接真实批次数据）
   --------------------------------------------------------------------------
   四区（顶栏摘要 / 差异表 / 证据抽屉 / 提交条）读同一批数据：
   - Tauri 环境：经 window.__TAURI__.core.invoke 调后端命令（list_batches /
     get_batch_detail / get_evidence / toggle_check / start_batch / submit_batch /
     cancel_batch / export_audit / get_dirty_preview / get_config / set_config /
     open_inbox），业务全部在 Rust 内核（costreview_core::batchops），本文件只渲染。
   - 浏览器预览（无 Tauri）或 ?state= 覆盖：读 mock/batch.js 骨架数据，七态可截图。

   字段契约见 DATA-CONTRACT.md：蛇形 → 驼峰的映射只发生在 normalizeBatch()，
   渲染层只认归一化后的驼峰结构。金额/差异率一律字符串原样显示（内核十进制精度），
   界面不做二次格式化；无基数显示「—」不显示 0%。
   ========================================================================== */

(function () {
  "use strict";

  /* ---------------------------------------------------------------------
     零、Tauri IPC 桥
     --------------------------------------------------------------------- */

  var TAURI =
    window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke
      ? window.__TAURI__.core
      : null;

  function invoke(command, args) {
    if (!TAURI) {
      return Promise.reject(new Error("当前不在桌面壳内运行（无 Tauri IPC）"));
    }
    return TAURI.invoke(command, args || {}).then(
      function (value) {
        return value;
      },
      function (err) {
        // Tauri 拒绝时可能是字符串或 Error；统一成可读消息
        var msg = err && err.message ? err.message : String(err);
        return Promise.reject(new Error(msg));
      }
    );
  }

  /* ---------------------------------------------------------------------
     一、归一化：mock fixture 与真实 IPC 共用同一内部结构（契约唯一映射点）
     --------------------------------------------------------------------- */

  function normalizeRow(row) {
    var handles = row.evidence_handles || [];
    var evidence = row.evidence || {};
    return {
      itemId: row.item_id || "",
      costCenter: row.cost_center || "",
      costItem: row.cost_item || "",
      costElement: row.cost_element || "",
      period: row.period || "",
      actualAmount: row.actual_amount || "",
      budgetAmount: row.budget_amount || "",
      varianceAmount: row.variance_amount || "",
      varianceRate: row.variance_rate || "",
      direction: row.direction || "none",
      flags: row.flags || [],
      budgetVersion: row.budget_version || "",
      basis: row.basis || "",
      checked: !!row.checked,
      /* 证据取回失败被禁勾选的行（task 42：取不回 ⇒ 禁止勾选该条） */
      evidenceBlocked: !!row.evidence_blocked,
      handles: handles.map(function (value) {
        var ev = evidence[value] || {};
        return {
          value: value,
          short: value.length > 12 ? value.slice(0, 12) : value,
          file: ev.file || "",
          lineNo: ev.line_no || 0,
          rawLine: ev.raw_line || "",
          snippet: ev.snippet || "",
        };
      }),
      sourceLineNos: row.source_line_nos || [],
    };
  }

  function normalizeBatch(raw) {
    var batch = raw.batch || {};
    var summary = raw.summary || {};
    var submit = raw.submit || {};
    return {
      batch: {
        batchRef: batch.batch_ref || "",
        period: batch.period || "",
        budgetVersion: batch.budget_version || "",
        state: batch.state || "",
        degraded: !!batch.degraded,
        sourceFiles: batch.source_files || [],
      },
      summary: {
        totalAmount: summary.total_amount || "",
        varianceCount: summary.variance_count || 0,
        consistency: summary.recompute_consistency || "",
        pendingCheck: summary.pending_check || 0,
        trayPending: summary.tray_pending_batches || 0,
      },
      rows: (raw.rows || []).map(normalizeRow),
      submit: {
        idempotencyFingerprint: submit.idempotency_fingerprint || "",
        targetSystem: submit.target_system || "",
        receiptNo: submit.receipt_no || "",
        statusLamp: submit.status_lamp || "idle",
      },
      loading: raw.loading || { done: 0, total: 0, skeleton_rows: 6 },
      error: raw.error || { title: "", detail: "", headers: [] },
    };
  }

  /* ---------------------------------------------------------------------
     二、数据源：Tauri 环境读真实台账；否则读 mock（骨架七态可截图）
     --------------------------------------------------------------------- */

  var state = {
    view: null,
    filter: "",
    page: 1,
    selectedHandle: null,
    currentBatchRef: null,
    batchList: [],
    pendingReview: 0,
    lastTrigger: null,
  };

  var PAGE_SIZE = 200; /* 超过 200 行分页（UI_BASELINE 表格纪律） */

  function currentStateOverride() {
    var match = /[?&]state=(loading|empty|error)/.exec(window.location.search || "");
    return match ? match[1] : "";
  }

  function loadBatchList() {
    if (!TAURI) return Promise.resolve(null);
    return invoke("list_batches").then(function (res) {
      state.batchList = (res && res.batches) || [];
      state.pendingReview = (res && res.pending_review) || 0;
      return state.batchList;
    });
  }

  function loadBatch() {
    var override = currentStateOverride();
    if (!TAURI || override) {
      return Promise.resolve(normalizeBatch(window.__MOCK_BATCH__ || {}));
    }
    return loadBatchList().then(function (batches) {
      if (!batches || batches.length === 0) {
        /* 空台账：空态视图（行动入口 = 打开投递目录） */
        return normalizeBatch({
          batch: { batch_ref: "", period: "", budget_version: "", state: "EMPTY", degraded: false, source_files: [] },
          summary: { total_amount: "", variance_count: 0, recompute_consistency: "", pending_check: 0, tray_pending_batches: 0 },
          rows: [],
          submit: { idempotency_fingerprint: "", target_system: "", receipt_no: "", status_lamp: "idle" },
        });
      }
      var ref = state.currentBatchRef;
      var exists = batches.some(function (b) {
        return b.batch_ref === ref;
      });
      if (!exists || !ref) {
        ref = batches[0].batch_ref;
        state.currentBatchRef = ref;
      }
      return invoke("get_batch_detail", { batchRef: ref }).then(function (raw) {
        var view = normalizeBatch(raw);
        view.summary.trayPending = state.pendingReview;
        return view;
      });
    });
  }

  function refreshAfterMutation() {
    /* 勾选/提交/起批/取消后：刷新批次列表（角标 + 切换器）与当前详情 */
    return loadBatchList()
      .then(function () {
        return loadBatch();
      })
      .then(function (view) {
        if (!view) return;
        state.view = view;
        renderAll(view, "");
      })
      .catch(function (err) {
        showToast("error", "刷新失败：" + err.message);
      });
  }

  /* ---------------------------------------------------------------------
     三、小工具
     --------------------------------------------------------------------- */

  function el(tag, className, text) {
    var node = document.createElement(tag);
    if (className) {
      node.className = className;
    }
    if (text !== undefined && text !== null) {
      node.textContent = text;
    }
    return node;
  }

  function icon(name) {
    var svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("class", "icon");
    svg.setAttribute("aria-hidden", "true");
    var use = document.createElementNS("http://www.w3.org/2000/svg", "use");
    use.setAttribute("href", "#icon-" + name);
    svg.appendChild(use);
    return svg;
  }

  function byId(id) {
    return document.getElementById(id);
  }

  var FLAG_LABEL = {
    incomparable: { text: "口径不可比", icon: "circle-slash" },
    unmatched: { text: "未匹配", icon: "circle-slash" },
    无基数: { text: "无基数", icon: "circle-slash" },
  };

  var app = byId("app");
  var toastTimer = null;

  function showToast(kind, text) {
    var toast = byId("toast");
    toast.className = "toast toast--" + (kind === "error" ? "error" : "ok");
    var use = toast.querySelector("use");
    if (use) {
      use.setAttribute("href", kind === "error" ? "#icon-circle-alert" : "#icon-circle-check");
    }
    byId("toast-text").textContent = text;
    toast.hidden = false;
    if (toastTimer) window.clearTimeout(toastTimer);
    toastTimer = window.setTimeout(function () {
      toast.hidden = true;
    }, 5000);
  }

  function openModal(options) {
    var modal = byId("modal");
    byId("modal-title").textContent = options.title || "—";
    var body = byId("modal-body");
    body.textContent = "";
    if (options.body) body.appendChild(options.body);
    var foot = byId("modal-foot");
    foot.textContent = "";
    (options.buttons || []).forEach(function (spec) {
      var btn = el("button", "btn " + (spec.primary ? "btn--primary" : "btn--ghost"), spec.label);
      btn.type = "button";
      btn.addEventListener("click", function () {
        if (spec.onClick) spec.onClick(closeModal);
        else closeModal();
      });
      foot.appendChild(btn);
    });
    modal.hidden = false;
    var focusTarget = modal.querySelector("input, button.btn--primary, button");
    if (focusTarget) focusTarget.focus();
  }

  function closeModal() {
    byId("modal").hidden = true;
    if (state.lastTrigger && state.lastTrigger.focus) {
      try {
        state.lastTrigger.focus();
      } catch (e) {
        /* 节点已移出文档时忽略 */
      }
    }
    state.lastTrigger = null;
  }

  /* ---------------------------------------------------------------------
     四、渲染
     --------------------------------------------------------------------- */

  function renderTopbar(view) {
    var b = view.batch;
    var stateText = b.state && b.state !== "EMPTY" ? " · " + b.state : "";
    byId("batch-meta").textContent = b.batchRef
      ? "批次 " + b.batchRef + " · 期间 " + (b.period || "—") +
        " · 预算版本 " + (b.budgetVersion || "—") + stateText
      : "台账还没有批次 · 把材料放进 cost-inbox/ 即可起批";
    byId("tray-count").textContent = "待复核 " + view.summary.trayPending + " 批";
    renderBatchSelector();
  }

  function renderBatchSelector() {
    var select = byId("batch-select");
    select.textContent = "";
    if (!TAURI) {
      var opt = el("option", null, "骨架数据（mock）");
      opt.value = "__mock__";
      select.appendChild(opt);
      select.disabled = true;
      return;
    }
    select.disabled = state.batchList.length === 0;
    state.batchList.forEach(function (b) {
      var option = el("option", null, b.batch_ref + "（" + b.state + "）");
      option.value = b.batch_ref;
      if (b.batch_ref === state.currentBatchRef) option.selected = true;
      select.appendChild(option);
    });
  }

  function renderSummary(view) {
    byId("sum-total").textContent = view.summary.totalAmount || "—";
    byId("sum-count").textContent = String(view.summary.varianceCount);
    byId("sum-consistency").textContent = view.summary.consistency || "—";
    byId("sum-pending").textContent = String(view.summary.pendingCheck);
  }

  function filteredRows(view) {
    var keyword = state.filter.trim();
    if (!keyword) {
      return view.rows;
    }
    return view.rows.filter(function (row) {
      return [row.costCenter, row.costItem, row.costElement, row.period]
        .join(" ")
        .indexOf(keyword) >= 0;
    });
  }

  function buildVarianceCell(row) {
    var cell = el("td", "num");
    var wrap = el("span", "variance variance--" + row.direction);
    if (row.direction === "up") {
      wrap.appendChild(icon("trending-up"));
    } else if (row.direction === "down") {
      wrap.appendChild(icon("trending-down"));
    } else {
      wrap.appendChild(icon("circle-slash"));
    }
    wrap.appendChild(el("span", null, row.varianceAmount || "—"));
    cell.appendChild(wrap);
    return cell;
  }

  function buildHandleCell(row) {
    var cell = el("td", "col-handle");
    if (!row.handles.length) {
      cell.appendChild(el("span", "flag", "无证据句柄"));
      return cell;
    }
    row.handles.forEach(function (handle) {
      var badge = el(
        "button",
        "handle" + (row.evidenceBlocked ? " handle--unresolvable" : "")
      );
      badge.type = "button";
      badge.appendChild(icon("link-2"));
      badge.appendChild(el("span", null, handle.short));
      badge.setAttribute("data-handle", handle.value);
      badge.setAttribute(
        "title",
        row.evidenceBlocked
          ? "原文取不回（该条已禁止勾选）——点重试查看原因"
          : "按句柄取回原始明细行"
      );
      cell.appendChild(badge);
    });
    return cell;
  }

  function buildFlagsCell(row) {
    var node = document.createDocumentFragment();
    row.flags.forEach(function (flag) {
      var meta = FLAG_LABEL[flag];
      if (!meta) {
        return;
      }
      var span = el("span", "flag");
      span.appendChild(icon(meta.icon));
      span.appendChild(el("span", null, meta.text));
      node.appendChild(span);
    });
    return node;
  }

  function renderRows(view) {
    var body = byId("variance-body");
    body.textContent = "";
    var rows = filteredRows(view);
    var totalPages = Math.max(1, Math.ceil(rows.length / PAGE_SIZE));
    if (state.page > totalPages) state.page = totalPages;
    if (state.page < 1) state.page = 1;
    var start = (state.page - 1) * PAGE_SIZE;
    var pageRows = rows.slice(start, start + PAGE_SIZE);

    pageRows.forEach(function (row) {
      var tr = el("tr");
      var classes = [];
      if (row.direction === "up") classes.push("is-up");
      if (row.checked && row.handles.length) classes.push("is-checked");
      if (classes.length) tr.className = classes.join(" ");

      var checkCell = el("td", "col-check");
      var check = el("input", "check");
      check.type = "checkbox";
      check.checked = row.checked;
      check.disabled = !row.handles.length || row.evidenceBlocked;
      check.setAttribute(
        "aria-label",
        (row.evidenceBlocked ? "（原文取不回，禁止勾选） " : "") + "勾选 " + row.itemId
      );
      check.addEventListener("change", function () {
        onToggleCheck(row, check);
      });
      checkCell.appendChild(check);
      tr.appendChild(checkCell);

      tr.appendChild(el("td", "col-center", row.costCenter));

      var itemCell = el("td", "col-item", row.costItem);
      itemCell.appendChild(buildFlagsCell(row));
      tr.appendChild(itemCell);

      tr.appendChild(el("td", "col-element", row.costElement));
      tr.appendChild(el("td", "col-period", row.period));
      tr.appendChild(el("td", "num", row.actualAmount || "—"));
      tr.appendChild(el("td", "num", row.budgetAmount || "—"));
      tr.appendChild(buildVarianceCell(row));
      tr.appendChild(el("td", "num", row.varianceRate || "—"));
      tr.appendChild(buildHandleCell(row));
      body.appendChild(tr);
    });

    byId("row-count").textContent = rows.length + " / " + view.rows.length + " 条";
    renderPager(rows.length, totalPages);
  }

  function renderPager(totalRows, totalPages) {
    var foot = byId("table-foot");
    if (totalPages <= 1) {
      foot.hidden = true;
      return;
    }
    foot.hidden = false;
    byId("pager-info").textContent =
      "第 " + state.page + " / " + totalPages + " 页 · 共 " + totalRows + " 条（每页 " + PAGE_SIZE + "）";
    byId("btn-page-prev").disabled = state.page <= 1;
    byId("btn-page-next").disabled = state.page >= totalPages;
  }

  function onToggleCheck(row, check) {
    if (!TAURI) {
      /* 骨架模式：只改可见状态 */
      row.checked = check.checked;
      check.closest("tr").classList.toggle("is-checked", row.checked && row.handles.length > 0);
      renderSubmitBar(state.view);
      return;
    }
    invoke("toggle_check", {
      batchRef: row.__batchRef || state.currentBatchRef,
      itemId: row.itemId,
      checked: check.checked,
    }).then(
      function (pendingLeft) {
        row.checked = check.checked;
        if (state.view) {
          state.view.summary.pendingCheck = typeof pendingLeft === "number" ? pendingLeft : state.view.summary.pendingCheck;
          byId("sum-pending").textContent = String(state.view.summary.pendingCheck);
        }
        var tr = check.closest("tr");
        if (tr) tr.classList.toggle("is-checked", row.checked && row.handles.length > 0);
        renderSubmitBar(state.view);
        if (row.checked && state.view.summary.pendingCheck === 0) {
          showToast("ok", "本批已全部勾选，可提交（批次已推进到待复核完成）");
        }
      },
      function (err) {
        check.checked = !check.checked; /* 落账失败回弹 */
        showToast("error", "勾选保存失败：" + err.message);
      }
    );
  }

  function renderDrawerLoading(handleValue) {
    byId("drawer-empty").hidden = true;
    byId("drawer-raw").textContent = "";
    var loading = el("p", "drawer__loading");
    var spin = icon("loader-circle");
    spin.setAttribute("class", "icon icon--spin");
    loading.appendChild(spin);
    loading.appendChild(el("span", null, "正在按句柄取回原文…"));
    byId("drawer-raw").appendChild(loading);
    byId("drawer-lines").textContent = "—";
    byId("drawer-snippet").textContent = "—";
  }

  function renderDrawerError(message, retry) {
    byId("drawer-empty").hidden = true;
    byId("drawer-raw").textContent = "";
    var box = el("p", "drawer__error", message);
    byId("drawer-raw").appendChild(box);
    if (retry) {
      var btn = el("button", "btn btn--ghost btn--sm", "重试取回");
      btn.type = "button";
      btn.addEventListener("click", retry);
      byId("drawer-raw").appendChild(btn);
    }
    byId("drawer-lines").textContent = "—";
    byId("drawer-snippet").textContent = "—";
  }

  function findRowAndHandle(view, handleValue) {
    var row = null;
    var handle = null;
    view.rows.forEach(function (candidate) {
      candidate.handles.forEach(function (h) {
        if (h.value === handleValue) {
          row = candidate;
          handle = h;
        }
      });
    });
    return { row: row, handle: handle };
  }

  function renderDrawerContent(view, row, handle, evidence) {
    byId("drawer-empty").hidden = true;
    var rawText = evidence.raw_line || handle.rawLine || "—";
    var snippetText = evidence.snippet || handle.snippet || "";
    byId("drawer-raw").textContent = "";
    byId("drawer-raw").appendChild(el("code", null, rawText));
    var fileLabel = evidence.file || handle.file || "";
    var lineLabel = evidence.line_no || handle.lineNo || 0;
    byId("drawer-lines").textContent =
      fileLabel && lineLabel ? fileLabel + " 第 " + lineLabel + " 行" : "—";
    byId("drawer-basis").textContent = row.basis || "—";

    var snippet = el("p", "drawer__snippet");
    var at = snippetText ? rawText.indexOf(snippetText) : -1;
    if (at >= 0) {
      snippet.appendChild(document.createTextNode(rawText.slice(0, at)));
      snippet.appendChild(el("mark", null, rawText.slice(at, at + snippetText.length)));
      snippet.appendChild(document.createTextNode(rawText.slice(at + snippetText.length)));
    } else {
      snippet.textContent = rawText || "—";
    }
    byId("drawer-snippet").textContent = "";
    byId("drawer-snippet").appendChild(snippet);
  }

  function openDrawer(view, handleValue) {
    state.selectedHandle = handleValue;
    app.setAttribute("data-drawer", "open");
    byId("drawer").setAttribute("aria-hidden", "false");
    var found = findRowAndHandle(view, handleValue);
    if (!found.row || !found.handle) {
      byId("drawer-empty").hidden = false;
      return;
    }
    if (!TAURI) {
      renderDrawerContent(view, found.row, found.handle, {});
      return;
    }
    renderDrawerLoading(handleValue);
    invoke("get_evidence", { handle: handleValue }).then(
      function (evidence) {
        /* 取回成功：解除该行的禁勾选标记 */
        if (found.row.evidenceBlocked) {
          found.row.evidenceBlocked = false;
          renderRows(view);
        }
        renderDrawerContent(view, found.row, found.handle, evidence);
      },
      function (err) {
        /* 取不回：可读错误 + 禁止勾选该条（task 42 硬闸门语义） */
        found.row.evidenceBlocked = true;
        renderRows(view);
        renderDrawerError(
          err.message + "——该条已禁止勾选提交；原始明细文件恢复或重投本批后可重试。",
          function () {
            openDrawer(view, handleValue);
          }
        );
      }
    );
  }

  function closeDrawer() {
    state.selectedHandle = null;
    app.setAttribute("data-drawer", "closed");
    byId("drawer").setAttribute("aria-hidden", "true");
  }

  function renderSubmitBar(view) {
    if (!view) return;
    byId("idem-fingerprint").textContent = view.submit.idempotencyFingerprint || "—";
    byId("submit-target").textContent = view.submit.targetSystem || "—";
    byId("receipt-no").textContent = view.submit.receiptNo || "未提交";

    var lamp = byId("status-lamp");
    lamp.setAttribute("data-lamp", view.submit.statusLamp);
    var lampText = {
      idle: "未提交",
      pending: "待人工确认",
      submitted: "已提交",
      degraded: "降级产物（无模型）",
      failed: "失败，可重投",
    }[view.submit.statusLamp] || "未提交";
    byId("status-lamp-text").textContent = lampText;

    var checkable = view.rows.filter(function (row) {
      return row.handles.length > 0;
    });
    var pending = checkable.filter(function (row) {
      return !row.checked;
    });
    var button = byId("btn-submit");
    button.disabled = pending.length > 0 || checkable.length === 0;
    byId("submit-hint").textContent =
      checkable.length === 0
        ? "本批没有可提交的条目"
        : pending.length > 0
        ? "还差 " + pending.length + " 条未勾选"
        : "已勾选 " + checkable.length + " 条，可提交";
  }

  function renderSkeleton(count) {
    var box = byId("skeleton-rows");
    box.textContent = "";
    for (var i = 0; i < count; i += 1) {
      box.appendChild(el("div", "skeleton-row"));
    }
  }

  function showLayer(name) {
    ["loading", "empty", "error"].forEach(function (key) {
      byId("state-" + key).hidden = key !== name;
    });
    var table = byId("variance-table");
    table.style.visibility = name ? "hidden" : "";
    /* 错态重试入口（真实模式下重新拉取台账） */
    if (name === "error" && TAURI && !byId("btn-error-retry")) {
      var retry = el("button", "btn btn--ghost", "重试");
      retry.type = "button";
      retry.id = "btn-error-retry";
      retry.style.marginLeft = "var(--space-2)";
      retry.addEventListener("click", function () {
        boot();
      });
      var errMeta = byId("state-error").querySelector(".state-error__headers");
      if (errMeta && errMeta.parentNode) {
        errMeta.parentNode.insertBefore(retry, errMeta.nextSibling);
      }
    }
  }

  function render(view, options) {
    var opts = options || {};
    renderTopbar(view);
    renderSummary(view);
    renderRows(view);
    renderSubmitBar(view);

    if (opts.state === "loading") {
      byId("loading-done").textContent = String(view.loading.done);
      byId("loading-total").textContent = String(view.loading.total);
      renderSkeleton(view.loading.skeleton_rows || 6);
      showLayer("loading");
    } else if (opts.state === "empty") {
      showLayer("empty");
    } else if (opts.state === "error") {
      byId("error-title").textContent = view.error.title;
      byId("error-detail").textContent = view.error.detail;
      byId("error-headers").textContent = (view.error.headers || []).join(" · ");
      showLayer("error");
    } else {
      showLayer("");
    }

    if (opts.handle) {
      openDrawer(view, opts.handle);
    }
  }

  function renderAll(view, forcedState) {
    render(view, { state: forcedState || currentStateOverride() });
  }

  /* ---------------------------------------------------------------------
     五、动作（全部经 IPC 到内核；骨架模式只给可读提示）
     --------------------------------------------------------------------- */

  function actionStartBatch(trigger) {
    if (!TAURI) {
      showToast("ok", "骨架模式：未连接台账（桌面壳内点按即真实起批）");
      return;
    }
    state.lastTrigger = trigger;
    var view = state.view || normalizeBatch({});
    byId("loading-done").textContent = "0";
    byId("loading-total").textContent = String(view.rows.length || 0);
    renderSkeleton(6);
    showLayer("loading");
    invoke("start_batch").then(
      function (report) {
        var landed = (report.landed || []).length;
        var deduped = (report.deduped || []).length;
        var errors = report.errors || [];
        if (landed > 0) {
          state.currentBatchRef = report.landed[0].batch_ref;
        }
        refreshAfterMutation().then(function () {
          var parts = [];
          if (landed) parts.push("落地 " + landed + " 批");
          if (deduped) parts.push("去重跳过 " + deduped + " 批");
          showToast(errors.length ? "error" : "ok", parts.join("，") || "投递目录没有新批次");
          errors.forEach(function (e) {
            showToast("error", e);
          });
        });
      },
      function (err) {
        showLayer("");
        showToast("error", "起批失败：" + err.message);
      }
    );
  }

  function actionOpenInbox(trigger) {
    if (!TAURI) {
      showToast("ok", "骨架模式：投递目录为 cost-inbox/（桌面壳内点按即打开资源管理器）");
      return;
    }
    invoke("open_inbox").then(
      function (dir) {
        showToast("ok", "已打开投递目录：" + dir);
      },
      function (err) {
        showToast("error", "打开投递目录失败：" + err.message);
      }
    );
  }

  function actionSubmit(trigger) {
    if (!TAURI) {
      showToast("ok", "骨架模式：未连接台账（桌面壳内提交走真实出站协议）");
      return;
    }
    var view = state.view;
    if (!view || !view.batch.batchRef) return;
    state.lastTrigger = trigger;
    trigger.disabled = true;
    byId("submit-hint").textContent = "提交中（幂等键保护，可安全重试）…";
    invoke("submit_batch", { batchRef: view.batch.batchRef }).then(
      function (result) {
        trigger.disabled = false;
        if (result.status === "submitted" || result.status === "degraded") {
          view.submit.statusLamp = result.status === "degraded" ? "degraded" : "submitted";
          view.submit.receiptNo = result.receipt_no || "";
          renderSubmitBar(view);
          showToast("ok", "提交成功，回执号 " + (result.receipt_no || "—"));
        } else {
          view.submit.statusLamp = "failed";
          renderSubmitBar(view);
          showToast("error", result.error || "提交失败，可原键重投");
        }
        refreshAfterMutation();
      },
      function (err) {
        trigger.disabled = false;
        if (view) {
          view.submit.statusLamp = "failed";
          renderSubmitBar(view);
        }
        showToast("error", "提交被拒：" + err.message);
      }
    );
  }

  function actionExport(trigger) {
    if (!TAURI) {
      showToast("ok", "骨架模式：审计包导出在桌面壳内走内核 zip 导出");
      return;
    }
    var view = state.view;
    if (!view || !view.batch.batchRef) return;
    invoke("export_audit", { batchRef: view.batch.batchRef }).then(
      function (msg) {
        showToast("ok", msg);
      },
      function (err) {
        showToast("error", "导出失败：" + err.message);
      }
    );
  }

  function actionSettings(trigger) {
    state.lastTrigger = trigger;
    if (!TAURI) {
      showToast("ok", "骨架模式：阈值设置面板在桌面壳内连台账留痕");
      return;
    }
    invoke("get_config").then(
      function (cfg) {
        var body = el("div");
        var fields = [
          { key: "gate_variance_rate_pct", label: "门控阈值（差异率 %，偏差点名的下限）" },
          { key: "absolute_amount_threshold", label: "绝对金额阈值（元）" },
          { key: "shard_threshold", label: "提交分片阈值（每片最大条目数）" },
        ];
        var inputs = {};
        fields.forEach(function (f) {
          var wrap = el("div", "modal__field");
          wrap.appendChild(el("label", "modal__field-label", f.label));
          var input = el("input", "modal__input");
          input.type = "text";
          input.inputMode = "decimal";
          input.value = String(cfg[f.key]);
          wrap.appendChild(input);
          body.appendChild(wrap);
          inputs[f.key] = input;
        });
        body.appendChild(
          el("p", "modal__hint", "保存即原子替换写 config/runtime.json，变更记台账留痕；下一批起生效，本批口径不变。")
        );
        openModal({
          title: "运行期阈值设置",
          body: body,
          buttons: [
            { label: "取消" },
            {
              label: "保存",
              primary: true,
              onClick: function (close) {
                var changed = fields.filter(function (f) {
                  return inputs[f.key].value !== String(cfg[f.key]);
                });
                if (changed.length === 0) {
                  close();
                  return;
                }
                Promise.all(
                  changed.map(function (f) {
                    return invoke("set_config", { key: f.key, value: inputs[f.key].value });
                  })
                ).then(
                  function () {
                    close();
                    showToast("ok", "已保存 " + changed.length + " 项阈值（下一批起生效，变更已留痕）");
                  },
                  function (err) {
                    showToast("error", "保存失败：" + err.message);
                  }
                );
              },
            },
          ],
        });
      },
      function (err) {
        showToast("error", "读取配置失败：" + err.message);
      }
    );
  }

  function actionCancel(trigger) {
    state.lastTrigger = trigger;
    if (!TAURI) {
      showToast("ok", "骨架模式：取消本批在桌面壳内连状态机台账");
      return;
    }
    var view = state.view;
    if (!view || !view.batch.batchRef) return;
    var body = el("div");
    body.appendChild(
      el("p", null, "把批次 " + view.batch.batchRef + " 标记为取消（FAILED）？")
    );
    body.appendChild(
      el("p", "modal__hint", "取消会记入状态迁移台账（操作者 + 原因）；已提交类终态批次不可取消。")
    );
    openModal({
      title: "取消本批",
      body: body,
      buttons: [
        { label: "再想想" },
        {
          label: "确认取消",
          primary: true,
          onClick: function (close) {
            invoke("cancel_batch", {
              batchRef: view.batch.batchRef,
              reason: "人工取消（界面操作）",
            }).then(
              function (msg) {
                close();
                showToast("ok", msg);
                refreshAfterMutation();
              },
              function (err) {
                close();
                showToast("error", "取消失败：" + err.message);
              }
            );
          },
        },
      ],
    });
  }

  function actionViewDirty(trigger) {
    state.lastTrigger = trigger;
    if (!TAURI) {
      showToast("ok", "骨架模式：脏数据预览在桌面壳内读批次隔离区");
      return;
    }
    var view = state.view;
    if (!view || !view.batch.batchRef) return;
    invoke("get_dirty_preview", { batchRef: view.batch.batchRef }).then(
      function (rows) {
        var body = el("div");
        if (!rows.length) {
          body.appendChild(el("p", "modal__hint", "本批隔离区没有记录。"));
        } else {
          var list = el("ul", "modal__dirty-list");
          rows.forEach(function (r) {
            var item = el("li", "modal__dirty-item");
            item.appendChild(el("p", "modal__dirty-meta", "第 " + r.line_no + " 行 · " + r.reason));
            item.appendChild(el("p", "modal__dirty-raw", r.raw));
            list.appendChild(item);
          });
          body.appendChild(list);
          body.appendChild(el("p", "modal__hint", "仅显示前 5 行；完整隔离区见批次 reports/quarantine.csv。"));
        }
        openModal({ title: "脏数据（隔离区前 5 行）", body: body, buttons: [{ label: "关闭" }] });
      },
      function (err) {
        showToast("error", err.message);
      }
    );
  }

  function bind() {
    byId("variance-body").addEventListener("click", function (event) {
      var badge = event.target.closest ? event.target.closest(".handle") : null;
      if (badge) {
        openDrawer(state.view, badge.getAttribute("data-handle"));
      }
    });

    byId("btn-drawer-close").addEventListener("click", closeDrawer);

    byId("filter-text").addEventListener("input", function (event) {
      state.filter = event.target.value || "";
      state.page = 1;
      if (state.view) renderRows(state.view);
    });

    byId("batch-select").addEventListener("change", function (event) {
      state.currentBatchRef = event.target.value;
      state.page = 1;
      state.filter = "";
      byId("filter-text").value = "";
      closeDrawer();
      loadBatch().then(function (view) {
        state.view = view;
        renderAll(view, "");
      });
    });

    byId("btn-page-prev").addEventListener("click", function () {
      state.page -= 1;
      if (state.view) renderRows(state.view);
    });
    byId("btn-page-next").addEventListener("click", function () {
      state.page += 1;
      if (state.view) renderRows(state.view);
    });

    byId("btn-open-inbox").addEventListener("click", function (e) {
      actionOpenInbox(e.currentTarget);
    });
    byId("btn-open-inbox-empty").addEventListener("click", function (e) {
      actionOpenInbox(e.currentTarget);
    });
    byId("btn-start").addEventListener("click", function (e) {
      actionStartBatch(e.currentTarget);
    });
    byId("btn-settings").addEventListener("click", function (e) {
      actionSettings(e.currentTarget);
    });
    byId("btn-export").addEventListener("click", function (e) {
      actionExport(e.currentTarget);
    });
    byId("btn-submit").addEventListener("click", function (e) {
      actionSubmit(e.currentTarget);
    });
    byId("btn-filter").addEventListener("click", function () {
      byId("filter-text").focus();
    });
    byId("btn-view-dirty").addEventListener("click", function (e) {
      actionViewDirty(e.currentTarget);
    });
    byId("btn-cancel").addEventListener("click", function (e) {
      actionCancel(e.currentTarget);
    });

    byId("modal-close").addEventListener("click", closeModal);
    byId("modal-backdrop").addEventListener("click", closeModal);
    document.addEventListener("keydown", function (event) {
      if (event.key === "Escape" && !byId("modal").hidden) {
        closeModal();
      }
    });
  }

  /* ---------------------------------------------------------------------
     六、启动
     --------------------------------------------------------------------- */

  function boot() {
    loadBatch()
      .then(function (view) {
        state.view = view;
        if (!view.rows.length && !currentStateOverride() && TAURI && view.batch.state === "EMPTY") {
          renderAll(view, "empty");
        } else {
          renderAll(view, "");
        }
      })
      .catch(function (err) {
        /* 台账不可读等：错态给可读说明 + 重试入口 */
        var view = normalizeBatch({});
        view.error = {
          title: "台账读取失败",
          detail: err.message,
          headers: [],
        };
        state.view = view;
        renderAll(view, "error");
      });
  }

  bind();
  boot();
})();