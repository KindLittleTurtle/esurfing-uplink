/*!
 * esurfing-uplink 多实例控制面板 —— 前端逻辑
 *
 * 纯 vanilla JS（ES2020，非模块），无第三方库、无构建步骤。
 * 依赖 web/index.html 里的骨架 id；所有服务端字符串一律走 textContent。
 *
 * 分区：常量 · 状态 · DOM 工具 · HTTP · 格式化 · 派生状态 · 渲染 · 图表
 *       · 菜单 · 模态框 · 动作 · 轮询 · 启动
 */
(function () {
  'use strict';

  /* ============================================================
   * 1. 常量
   * ============================================================ */
  var POLL_VISIBLE_MS = 1000;      // 页面可见时的轮询间隔
  var POLL_HIDDEN_MS = 5000;       // 页面隐藏（document.hidden）时降频
  var POLL_BACKOFF_MAX_MS = 8000;  // 连续失败时的退避上限
  var REQ_TIMEOUT_MS = 4000;       // 单次请求超时
  var LOG_REFRESH_MS = 2000;       // 日志面板刷新间隔
  var HIST_POINTS = 60;            // 迷你图窗口点数

  var BUSY_LABEL = {
    login: '连接中…',
    logout: '断开中…',
    enable: '处理中…',
    disable: '处理中…',
    remove: '删除中…'
  };

  var ACTION_DONE = {
    login: '已发起认证',
    logout: '已断开，自动登录已暂停',
    enable: '已恢复自动登录',
    disable: '已暂停自动登录'
  };

  /* ============================================================
   * 2. 状态
   * ============================================================ */
  var state = {
    view: null,        // 最近一次成功的 /api/state
    selectedId: null,  // 主区展示的实例 id
    reachable: true,   // 最近一次轮询是否成功
    lastOkAt: 0,
    lastErr: '',
    fails: 0,
    sidebarSig: '',
    detailSig: '',
    busy: null,        // {id, action} —— 同一时刻只允许一个写操作
    menu: null,        // {box, anchor}
    modal: null,       // {layer, shell, dialog, opts, restore}
    logTimer: 0,
    logId: null
  };

  // 登录门状态：boot（检查会话）→ panel | login | setup | blocked
  var gate = {
    mode: 'boot',
    user: 'admin',
    busy: false,
    retryAt: 0,   // 429 冷却结束时间戳
    cooldown: 0   // 冷却倒计时定时器
  };

  var GATE_LABEL = {
    login: '登录',
    loginBusy: '登录中…',
    setup: '创建并进入',
    setupBusy: '创建中…'
  };

  var refs = {};     // 静态骨架节点
  var detail = {};   // 主区内可变节点
  var logView = null;
  var logStatus = null;
  var pollTimer = 0;

  /* ============================================================
   * 3. DOM 工具
   * ============================================================ */
  function el(tag, attrs, kids) {
    var n = document.createElement(tag);
    if (attrs) {
      Object.keys(attrs).forEach(function (k) {
        var v = attrs[k];
        if (v === null || v === undefined || v === false) return;
        if (k === 'class') {
          n.className = v;
        } else if (k === 'text') {
          n.textContent = String(v);
        } else if (k === 'dataset') {
          Object.keys(v).forEach(function (dk) { n.dataset[dk] = String(v[dk]); });
        } else if (k.slice(0, 2) === 'on' && typeof v === 'function') {
          n.addEventListener(k.slice(2).toLowerCase(), v);
        } else if (k === 'value') {
          n.value = v;
        } else {
          n.setAttribute(k, v === true ? '' : String(v));
        }
      });
    }
    if (kids) {
      (Array.isArray(kids) ? kids : [kids]).forEach(function (k) {
        if (k === null || k === undefined || k === false) return;
        n.appendChild(typeof k === 'object' ? k : document.createTextNode(String(k)));
      });
    }
    return n;
  }

  function clear(node) {
    while (node && node.firstChild) node.removeChild(node.firstChild);
  }

  function setText(node, text) {
    if (node && node.textContent !== String(text)) node.textContent = String(text);
  }

  function setClass(node, cls) {
    if (node && node.className !== cls) node.className = cls;
  }

  function show(node, on) {
    if (!node) return;
    if (on) node.removeAttribute('hidden');
    else node.setAttribute('hidden', '');
  }

  /* ============================================================
   * 4. HTTP
   * ============================================================ */
  function request(url, opts) {
    var o = opts || {};
    var ctl = new AbortController();
    var timer = setTimeout(function () { ctl.abort(); }, REQ_TIMEOUT_MS);
    var init = Object.assign({}, o, {
      cache: 'no-store',
      // 面板可能挂在 0.0.0.0 上，会话是 HttpOnly cookie：显式带上同源凭据，
      // 不依赖浏览器默认行为；跨站请求拿不到这份 cookie。
      credentials: 'same-origin',
      signal: ctl.signal
    });
    delete init.gateSafe;
    return fetch(url, init).then(function (res) {
      // 业务端点 401 = 会话被清掉/过期 → 回登录屏（登录、设置端点自己处理 401）
      if (res.status === 401 && !o.gateSafe) onSessionLost();
      return res;
    }).finally(function () { clearTimeout(timer); });
  }

  // 服务端把 retry_in 给成 "87s" 这样的字符串，这里统一收成秒数
  function retrySeconds(v) {
    if (typeof v === 'number' && isFinite(v)) return Math.max(0, Math.round(v));
    if (typeof v === 'string') {
      var m = /(\d+)/.exec(v);
      if (m) return parseInt(m[1], 10);
    }
    return 0;
  }

  function makeError(res, data) {
    var e = new Error((data && data.error) || ('请求失败（HTTP ' + res.status + '）'));
    e.status = res.status;
    e.field = (data && data.field) ? String(data.field) : '';
    e.retryIn = retrySeconds(data && data.retry_in);
    return e;
  }

  function postJSON(path, body, opts) {
    var init = {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body || {})
    };
    if (opts) Object.keys(opts).forEach(function (k) { init[k] = opts[k]; });
    return request(path, init).then(function (res) {
      return res.json().catch(function () { return null; }).then(function (data) {
        if (!res.ok || (data && data.error)) throw makeError(res, data);
        return data || { ok: true };
      });
    });
  }

  function loadSession() {
    return request('/api/session', { gateSafe: true }).then(function (res) {
      if (!res.ok) throw makeError(res, null);
      return res.json().catch(function () { return null; });
    });
  }

  function loadState() {
    return request('/api/state').then(function (res) {
      if (!res.ok) throw makeError(res, null);
      return res.json();
    });
  }

  function loadLog(id, n) {
    return request('/api/log?instance=' + encodeURIComponent(id) + '&n=' + (n || 200))
      .then(function (res) {
        if (!res.ok) throw makeError(res, null);
        return res.text();
      });
  }

  /* ============================================================
   * 5. 格式化
   * ============================================================ */
  var BPS_UNITS = ['B/s', 'KB/s', 'MB/s', 'GB/s'];

  function bpsParts(n) {
    var v = Number(n);
    if (!isFinite(v) || v < 0) v = 0;
    var i = 0;
    while (v >= 1024 && i < BPS_UNITS.length - 1) { v = v / 1024; i++; }
    var digits = i === 0 ? 0 : (v >= 100 ? 0 : (v >= 10 ? 1 : 2));
    return { v: v.toFixed(digits), u: BPS_UNITS[i] };
  }

  function fmtBps(n) {
    var p = bpsParts(n);
    return p.v + ' ' + p.u;
  }

  var BYTE_UNITS = ['B', 'KB', 'MB', 'GB', 'TB'];

  function fmtBytes(n) {
    var v = Number(n);
    if (!isFinite(v) || v < 0) v = 0;
    var i = 0;
    while (v >= 1024 && i < BYTE_UNITS.length - 1) { v = v / 1024; i++; }
    var digits = i === 0 ? 0 : (v >= 100 ? 0 : (v >= 10 ? 1 : 2));
    return v.toFixed(digits) + ' ' + BYTE_UNITS[i];
  }

  function fmtLink(n) {
    var v = Number(n);
    if (!isFinite(v) || v <= 0) return '—';
    if (v >= 1e9) return (v / 1e9).toFixed(v % 1e9 ? 1 : 0) + ' Gbps';
    if (v >= 1e6) return (v / 1e6).toFixed(v % 1e6 ? 1 : 0) + ' Mbps';
    if (v >= 1e3) return Math.round(v / 1e3) + ' Kbps';
    return Math.round(v) + ' bps';
  }

  function fmtDuration(sec) {
    var s = Math.max(0, Math.round(Number(sec) || 0));
    var d = Math.floor(s / 86400);
    var h = Math.floor((s % 86400) / 3600);
    var m = Math.floor((s % 3600) / 60);
    var r = s % 60;
    if (d > 0) return d + ' 天 ' + h + ' 小时';
    if (h > 0) return h + ' 小时 ' + m + ' 分';
    if (m > 0) return m + ' 分 ' + r + ' 秒';
    return r + ' 秒';
  }

  /** 账号打码：服务端已经打过码的原样显示，明文则自己打码。 */
  function maskAccount(a) {
    var s = String(a === null || a === undefined ? '' : a);
    if (!s) return '未设置账号';
    if (s.indexOf('*') >= 0) return s;
    if (s.length <= 4) return s;
    var head = Math.min(3, s.length - 4);
    return s.slice(0, head) + '****' + s.slice(s.length - 4);
  }

  function fmtClock(iso) {
    var s = String(iso || '');
    if (!s) return '';
    // 2026-12-03T01:20:03+08:00 → 2026-12-03 01:20
    var m = s.match(/^(\d{4})-(\d{2})-(\d{2})[T ](\d{2}):(\d{2})/);
    if (m) return m[1] + '-' + m[2] + '-' + m[3] + ' ' + m[4] + ':' + m[5];
    return s;
  }

  function nowClock() {
    var d = new Date();
    function p(v) { return (v < 10 ? '0' : '') + v; }
    return p(d.getHours()) + ':' + p(d.getMinutes()) + ':' + p(d.getSeconds());
  }

  /* ============================================================
   * 6. 派生状态
   * ============================================================ */
  function instances() {
    return (state.view && Array.isArray(state.view.instances)) ? state.view.instances : [];
  }

  function adapters() {
    return (state.view && Array.isArray(state.view.adapters)) ? state.view.adapters : [];
  }

  function instanceById(id) {
    var list = instances();
    for (var i = 0; i < list.length; i++) if (list[i].id === id) return list[i];
    return null;
  }

  function selectedInstance() {
    return state.selectedId ? instanceById(state.selectedId) : null;
  }

  function isPaused(inst) {
    return !!inst && inst.enabled === false;
  }

  function statusOf(inst) {
    if (!inst) return { tone: 'idle', label: '未选择', short: '—' };
    if (isPaused(inst)) return { tone: 'idle', label: '已暂停自动登录', short: '已暂停' };
    if (inst.online) return { tone: 'ok', label: '在线', short: '在线' };
    if (inst.logged_in) return { tone: 'warn', label: '已认证 · 未联网', short: '已认证' };
    /* 网卡自己没了（拔线/禁用/USB 拔掉）不是登录失败，要单独说清楚。 */
    if (inst.adapter_ok === false) return { tone: 'bad', label: '网卡离线：等它回来', short: '网卡离线' };
    /* 登录真的失败时必须说出来：以前这里只落到"离线"，用户看到的只有"外网不可达"。 */
    if (inst.last_error) return { tone: 'bad', label: '登录失败：' + inst.last_error, short: '登录失败' };
    if (inst.campus === false) return { tone: 'bad', label: '未接入校园网', short: '无校园网' };
    if (!inst.campus_known && inst.campus_reachable) return { tone: 'warn', label: '校园网段未知', short: '未知' };
    if (inst.internet) return { tone: 'warn', label: '外网可用 · 未认证', short: '外网可用' };
    return { tone: 'bad', label: '离线', short: '离线' };
  }

  /** 主动作：每屏只有一个 —— 未连接→立即连接，已连接→断开，已暂停→恢复。 */
  function primaryAction(inst) {
    if (!inst) return { action: 'login', label: '立即连接', danger: false };
    if (isPaused(inst)) return { action: 'enable', label: '恢复自动登录', danger: false };
    if (inst.online || inst.logged_in) return { action: 'logout', label: '断开', danger: true };
    return { action: 'login', label: '立即连接', danger: false };
  }

  function adapterText(a) {
    var s = a.name;
    if (a.ipv4) s += ' · ' + a.ipv4;
    if (!a.usable) {
      var owner = instanceById(a.bound_to);
      s += '（已被 ' + ((owner && owner.name) || a.bound_to || '其它实例') + ' 占用）';
    } else if (a.campus === true) {
      s += '（校园网）';
    } else if (a.campus === false) {
      s += '（不在校园网段）';
    } else if (a.campus_reachable) {
      s += '（校园网段未知，控制器可达）';
    } else if (a.campus === null || a.campus === undefined) {
      s += '（校园网段未知）';
    }
    return s;
  }

  /* ============================================================
   * 7. 渲染 · 顶栏
   * ============================================================ */
  function renderTopbar() {
    var v = state.view;
    var totals = (v && v.totals) || null;

    setText(refs.versionChip, v ? ('v' + (v.version || '?')) : 'v—');
    if (v) {
      var bits = [];
      if (v.host) bits.push('主机 ' + v.host);
      if (v.build) bits.push('构建 ' + fmtClock(v.build));
      if (v.uptime_sec !== undefined) bits.push('已运行 ' + fmtDuration(v.uptime_sec));
      refs.versionChip.title = bits.join(' · ') || '版本信息未提供';
    } else {
      refs.versionChip.title = '等待服务端状态';
    }

    setText(refs.totalRx, totals ? fmtBps(totals.down_bps) : '—');
    setText(refs.totalTx, totals ? fmtBps(totals.up_bps) : '—');

    // 全局在线状态：状态点 + 文字，颜色不是唯一表示
    var dot = refs.globalDot;
    var text;
    var tone;
    if (!state.reachable) {
      tone = 'bad';
      text = v ? '面板离线 · 显示最后数据' : '面板离线 · 重试中';
    } else if (!v) {
      tone = 'idle';
      text = '正在连接…';
    } else {
      var on = Number(totals && totals.online) || 0;
      var all = Number(totals && totals.instances) || instances().length;
      if (all === 0) {
        tone = 'idle';
        text = '没有实例';
      } else {
        tone = on === 0 ? 'bad' : (on === all ? 'ok' : 'warn');
        text = on + ' / ' + all + ' 在线';
      }
    }
    setClass(dot, 'dot dot--' + tone);
    setText(refs.globalText, text);

    // 离线提示：保留上次数据，只在顶栏明确告知
    show(refs.connChip, !state.reachable);
    if (!state.reachable) {
      var since = state.lastOkAt ? ('最后一次成功 ' + nowClockOf(state.lastOkAt)) : '尚未取到状态';
      refs.connChip.title = (state.lastErr || '无法连接面板') + ' · ' + since;
      setText(refs.connChip, '连接中断');
    }

    // 全局账号错误
    var ae = (v && v.account_error) ? String(v.account_error) : '';
    show(refs.globalError, !!ae);
    if (ae) setText(refs.globalError, '账号提示：' + ae);

    // 侧栏底部：主机 / 运行时长
    if (v) {
      var foot = [];
      foot.push(v.host || '本机');
      if (v.uptime_sec !== undefined) foot.push('已运行 ' + fmtDuration(v.uptime_sec));
      // 版本号顶部已有一枚 chip，这里不重复
      setText(refs.foot, foot.join(' · '));
    } else {
      setText(refs.foot, '');
    }
  }

  function nowClockOf(ts) {
    var d = new Date(ts);
    function p(v) { return (v < 10 ? '0' : '') + v; }
    return p(d.getHours()) + ':' + p(d.getMinutes()) + ':' + p(d.getSeconds());
  }

  /* ============================================================
   * 8. 渲染 · 侧栏（实例列表）
   * ============================================================ */
  function sidebarSig() {
    var v = state.view;
    if (!v) return 'loading';
    return instances().map(function (i) {
      return [i.id, i.name || '', i.iface || '', i.account || '', isPaused(i) ? '0' : '1'].join('~');
    }).join('|') + '#' + (state.selectedId || '');
  }

  function renderSidebar() {
    var sig = sidebarSig();
    if (sig !== state.sidebarSig) {
      state.sidebarSig = sig;
      rebuildSidebar();
    }
    updateSidebarValues();
  }

  function rebuildSidebar() {
    clear(refs.list);
    refs.rows = new Map();
    var list = instances();
    setText(refs.count, String(list.length));
    show(refs.sidebarEmpty, list.length === 0);

    list.forEach(function (inst) {
      var dot = el('span', { class: 'dot dot--idle', 'aria-hidden': 'true' });
      var name = el('span', { class: 'inst-name', text: inst.name || inst.id });
      var sub = el('span', { class: 'inst-sub', text: '' });
      var right = el('span', { class: 'inst-right', text: '' });
      var btn = el('button', {
        class: 'inst-row',
        type: 'button',
        dataset: { id: inst.id },
        'aria-current': inst.id === state.selectedId ? 'true' : 'false'
      }, [
        dot,
        el('span', { class: 'inst-main' }, [name, sub]),
        right
      ]);
      refs.list.appendChild(el('li', null, btn));
      refs.rows.set(inst.id, { btn: btn, dot: dot, name: name, sub: sub, right: right });
    });

    updateStripFade();
  }

  /**
   * 窄屏实例条能否继续右滑 —— 能就给 .has-more（右侧渐隐提示），滑到底去掉。
   * 宽屏走在侧栏竖向列表里，横向没有溢出，这个类自然不会被加上。
   */
  function updateStripFade() {
    var list = refs.list;
    if (!list) return;
    var rest = list.scrollWidth - list.clientWidth - list.scrollLeft;
    if (rest > 4) list.classList.add('has-more');
    else list.classList.remove('has-more');
  }

  function updateSidebarValues() {
    var list = instances();
    list.forEach(function (inst) {
      var row = refs.rows && refs.rows.get(inst.id);
      if (!row) return;
      var st = statusOf(inst);
      var sp = inst.speed || {};
      setClass(row.dot, 'dot dot--' + st.tone);
      setText(row.name, inst.name || inst.id);
      var subText = (inst.iface || '未绑定网卡') + ' · ' + maskAccount(inst.account);
      if (inst.adapter_ok === false) subText = '网卡离线 · ' + (inst.iface || '未绑定网卡');
      else if (inst.last_error) subText = '登录失败 · ' + String(inst.last_error).slice(0, 60);
      setText(row.sub, subText);
      // 在线时右列显示速率，否则显示状态文字（状态不只靠颜色）
      setText(row.right, st.tone === 'ok' ? fmtBps(sp.rx_bps) : st.short);
      row.btn.setAttribute('aria-current', inst.id === state.selectedId ? 'true' : 'false');
      row.btn.setAttribute('aria-label',
        (inst.name || inst.id) + '，' + st.label +
        '，网卡 ' + (inst.iface || '未绑定') +
        '，下载 ' + fmtBps(sp.rx_bps) + '，上传 ' + fmtBps(sp.tx_bps));
      row.btn.title = (inst.iface || '未绑定网卡') + ' · ' + maskAccount(inst.account) +
        (inst.last_error ? '\n最近错误：' + inst.last_error : '');
    });
  }

  /* ============================================================
   * 9. 渲染 · 主区
   * ============================================================ */
  function detailSig(inst) {
    return [
      inst.id, inst.name || '', inst.iface || '', inst.account || '',
      inst.last_error || ''
    ].join('\u0001');
  }

  function renderMain() {
    var inst = selectedInstance();
    var sig;
    if (inst) sig = 'i:' + detailSig(inst);
    else if (state.view) sig = 'empty';
    else sig = 'loading:' + (state.reachable ? '' : state.lastErr);

    if (sig !== state.detailSig) {
      state.detailSig = sig;
      if (inst) buildDetail(inst);
      else if (state.view) buildEmpty();
      else buildLoading();
    }
    if (inst) updateDetail(inst);
  }

  function buildLoading() {
    clear(refs.main);
    detail = {};
    refs.main.appendChild(el('div', { class: 'loading' }, [
      el('div', { class: 'spinner', 'aria-hidden': 'true' }),
      el('p', {
        class: 'loading-text',
        text: state.reachable
          ? '正在连接控制面板…'
          : '连不上面板：' + (state.lastErr || '请求失败')
      })
    ]));
  }

  function buildEmpty() {
    clear(refs.main);
    detail = {};
    var list = adapters();
    var free = list.filter(function (a) { return a.usable; }).length;
    var hint = list.length === 0
      ? '服务端没有报告任何网卡，先确认机器上有可用的上行网卡。'
      : '当前检测到 ' + list.length + ' 块网卡，其中 ' + free + ' 块可绑定；已被占用的网卡会标注归属。';

    refs.main.appendChild(el('section', { class: 'empty' }, [
      el('div', { class: 'empty-art', 'aria-hidden': 'true', text: '+' }),
      el('h1', { class: 'empty-title', text: '还没有实例' }),
      el('p', { class: 'empty-text' }, [
        '一个实例 = 一块网卡 + 一个账号。',
        el('br'),
        '先添加一块上行网卡，再填上校园网账号，客户端就会独立认证与保活。'
      ]),
      el('button', {
        class: 'btn btn--primary',
        type: 'button',
        text: '新建实例',
        onclick: openCreateModal
      }),
      el('p', { class: 'empty-hint', text: hint })
    ]));
  }

  function buildDetail(inst) {
    clear(refs.main);
    detail = {};

    /* --- 头部：名称 + 状态徽章 + 唯一主按钮 + ⋯ --- */
    var dot = el('span', { class: 'dot dot--idle', 'aria-hidden': 'true' });
    var badge = el('span', { class: 'badge badge--idle', text: '—' });
    var ifaceText = el('span', { class: 'detail-iface', text: inst.iface || '未绑定网卡' });
    var acctText = el('span', { class: 'detail-acct', text: maskAccount(inst.account) });

    var primary = el('button', { class: 'btn btn--primary', type: 'button' });
    primary.addEventListener('click', onPrimaryClick);

    var more = el('button', {
      class: 'btn btn--icon',
      type: 'button',
      'aria-haspopup': 'menu',
      'aria-expanded': 'false',
      'aria-label': '更多操作',
      title: '更多操作'
    }, [el('span', { 'aria-hidden': 'true', text: '⋯' })]);
    more.addEventListener('click', function (e) {
      e.stopPropagation();
      if (state.menu) closeMenu();
      else openMenuFor(more);
    });

    var head = el('header', { class: 'detail-head' }, [
      el('div', { class: 'detail-id' }, [
        el('div', { class: 'detail-title-row' }, [
          el('h1', { class: 'detail-name', text: inst.name || inst.id }),
          badge
        ]),
        el('div', { class: 'detail-sub' }, [
          dot,
          ifaceText,
          el('span', { class: 'detail-sep', 'aria-hidden': 'true', text: '·' }),
          acctText
        ])
      ]),
      el('div', { class: 'detail-actions' }, [primary, more])
    ]);

    /* --- 速率卡 --- */
    var rxVal = el('span', { class: 'speed-num', text: '0' });
    var rxUnit = el('span', { class: 'speed-unit', text: 'B/s' });
    var rxTotal = el('span', { class: 'speed-total', text: '累计 —' });
    var txVal = el('span', { class: 'speed-num', text: '0' });
    var txUnit = el('span', { class: 'speed-unit', text: 'B/s' });
    var txTotal = el('span', { class: 'speed-total', text: '累计 —' });

    var canvas = el('canvas', { class: 'chart', role: 'img', 'aria-label': '最近 60 秒的下载与上传速率' });
    var peakText = el('span', { class: 'chart-peak', text: '峰值 —' });
    var linkText = el('span', { class: 'chart-link', text: '链路 —' });

    var speedCard = el('section', { class: 'card card--speed' }, [
      el('div', { class: 'card-head' }, [
        el('h2', { text: '实时速率' }),
        el('span', { class: 'card-note', text: '最近 60 秒' })
      ]),
      el('div', { class: 'speed-grid' }, [
        el('div', { class: 'speed' }, [
          el('span', { class: 'speed-label' }, [
            el('span', { class: 'sw sw--rx', 'aria-hidden': 'true' }),
            '下载'
          ]),
          el('span', { class: 'speed-line' }, [rxVal, rxUnit]),
          rxTotal
        ]),
        el('div', { class: 'speed' }, [
          el('span', { class: 'speed-label' }, [
            el('span', { class: 'sw sw--tx', 'aria-hidden': 'true' }),
            '上传'
          ]),
          el('span', { class: 'speed-line' }, [txVal, txUnit]),
          txTotal
        ])
      ]),
      el('div', { class: 'chart-wrap' }, [canvas]),
      el('div', { class: 'chart-foot' }, [peakText, linkText])
    ]);

    /* --- 连接信息卡 --- */
    var tags = {
      campus: el('span', { class: 'tag', text: '—' }),
      internet: el('span', { class: 'tag', text: '—' }),
      lastOk: el('span', { class: 'mono', text: '—' })
    };

    function kv(k, v) {
      return el('div', { class: 'kv' }, [
        el('dt', { class: 'kv-k', text: k }),
        el('dd', { class: 'kv-v' }, v)
      ]);
    }

    var infoCard = el('section', { class: 'card card--info' }, [
      el('div', { class: 'card-head' }, [el('h2', { text: '连接信息' })]),
      el('div', null, [
        kv('账号', el('span', { class: 'mono', text: maskAccount(inst.account) })),
        kv('网卡', el('span', { text: inst.iface || '未绑定' })),
        kv('MAC', el('span', { class: 'mono', text: inst.iface_mac || '—' })),
        kv('校园网', tags.campus),
        kv('外网', tags.internet),
        kv('最近成功', tags.lastOk)
      ])
    ]);

    /* --- 错误卡（有 last_error 才出现） --- */
    var cards = [speedCard, infoCard];
    if (inst.last_error) {
      var errorText = el('p', { class: 'error-text', text: inst.last_error });
      detail.errorText = errorText;
      cards.push(el('section', { class: 'card card--error' }, [
        el('div', { class: 'card-head' }, [el('h2', { text: '最近错误' })]),
        errorText
      ]));
    }

    refs.main.appendChild(el('div', { class: 'detail' }, [
      head,
      el('div', { class: 'detail-grid' }, cards)
    ]));

    detail.dot = dot;
    detail.badge = badge;
    detail.iface = ifaceText;
    detail.acct = acctText;
    detail.primary = primary;
    detail.more = more;
    detail.rxVal = rxVal;
    detail.rxUnit = rxUnit;
    detail.rxTotal = rxTotal;
    detail.txVal = txVal;
    detail.txUnit = txUnit;
    detail.txTotal = txTotal;
    detail.chart = canvas;
    detail.peak = peakText;
    detail.link = linkText;
    detail.tagCampus = tags.campus;
    detail.tagInternet = tags.internet;
    detail.lastOk = tags.lastOk;

    updateDetail(inst);
    drawChart(inst);
  }

  function setBps(valNode, unitNode, n) {
    var p = bpsParts(n);
    setText(valNode, p.v);
    setText(unitNode, p.u);
  }

  function setTag(node, on, yes, no) {
    if (!node) return;
    setText(node, on ? yes : no);
    setClass(node, 'tag ' + (on ? 'tag--ok' : 'tag--bad'));
  }

  function updateDetail(inst) {
    if (!detail.badge) return;
    var st = statusOf(inst);
    var sp = inst.speed || {};

    setClass(detail.dot, 'dot dot--' + st.tone);
    setClass(detail.badge, 'badge badge--' + st.tone);
    /* 徽章是单行胶囊，装不下 reason 这种长句：
       超过 24 个字就退回短标签，长文放进 title/aria-label，
       完整原因本来就在下面的错误卡和实例列表的 title 里。 */
    setText(detail.badge, st.label.length > 24 ? st.short : st.label);
    detail.badge.title = st.label;
    detail.badge.setAttribute('aria-label', st.label);
    setText(detail.iface, inst.iface || '未绑定网卡');
    setText(detail.acct, maskAccount(inst.account));

    setBps(detail.rxVal, detail.rxUnit, sp.rx_bps);
    setBps(detail.txVal, detail.txUnit, sp.tx_bps);
    setText(detail.rxTotal, '累计 ' + fmtBytes(sp.rx_total));
    setText(detail.txTotal, '累计 ' + fmtBytes(sp.tx_total));

    setTag(detail.tagCampus, inst.campus !== false, '已接入', '未接入');
    setTag(detail.tagInternet, !!inst.internet, '可达', '不可达');
    setText(detail.lastOk, inst.last_ok || '从未成功');

    var link;
    var rx = Number(sp.link_rx_bps) || 0;
    var tx = Number(sp.link_tx_bps) || 0;
    if (rx && tx && rx === tx) link = '链路 ' + fmtLink(rx);
    else if (rx || tx) link = '链路 ↓' + fmtLink(rx) + ' ↑' + fmtLink(tx);
    else link = '链路未报告';
    setText(detail.link, link);
    if (sp.sampled_at) detail.link.title = '采样于 ' + fmtClock(sp.sampled_at);
    else detail.link.title = '';

    updatePrimary(inst);
    drawChart(inst);
  }

  function updatePrimary(inst) {
    if (!detail.primary) return;
    var busy = state.busy && state.busy.id === inst.id;
    var pa = primaryAction(inst);
    if (busy) {
      setText(detail.primary, BUSY_LABEL[state.busy.action] || '处理中…');
      detail.primary.disabled = true;
    } else {
      setText(detail.primary, pa.label);
      detail.primary.disabled = false;
    }
    setClass(detail.primary, 'btn ' + (pa.danger ? 'btn--outline-danger' : 'btn--primary'));
  }

  /* ============================================================
   * 10. 迷你折线图（canvas，自己画，无库）
   * ============================================================ */
  function cleanSeries(v) {
    if (!Array.isArray(v)) return [];
    var out = [];
    for (var i = 0; i < v.length; i++) {
      var n = Number(v[i]);
      out.push(isFinite(n) && n > 0 ? n : 0);
    }
    return out.length > HIST_POINTS ? out.slice(out.length - HIST_POINTS) : out;
  }

  function drawChart(inst) {
    var canvas = detail.chart;
    if (!canvas) return;
    var sp = (inst && inst.speed) || {};
    var rx = cleanSeries(sp.hist_rx);
    var tx = cleanSeries(sp.hist_tx);

    var dpr = window.devicePixelRatio || 1;
    var cssW = canvas.clientWidth;
    var cssH = canvas.clientHeight;
    if (!cssW || !cssH) { cssW = 560; cssH = 120; }
    var pxW = Math.max(1, Math.round(cssW * dpr));
    var pxH = Math.max(1, Math.round(cssH * dpr));
    if (canvas.width !== pxW || canvas.height !== pxH) {
      canvas.width = pxW;
      canvas.height = pxH;
    }

    var ctx = canvas.getContext('2d');
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, cssW, cssH);

    var padT = 8;
    var padB = 8;
    var h = Math.max(1, cssH - padT - padB);

    // 三条水平参考线
    ctx.lineWidth = 1;
    ctx.strokeStyle = 'rgba(255,255,255,0.05)';
    for (var g = 0; g <= 2; g++) {
      var y = Math.round(padT + (h * g) / 2) + 0.5;
      ctx.beginPath();
      ctx.moveTo(0, y);
      ctx.lineTo(cssW, y);
      ctx.stroke();
    }

    var n = Math.max(rx.length, tx.length);
    if (n < 2) {
      ctx.fillStyle = 'rgba(255,255,255,0.26)';
      ctx.font = '12px ' + getComputedStyle(document.body).fontFamily;
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillText('等待采样…', cssW / 2, cssH / 2);
      setText(detail.peak, '峰值 —');
      return;
    }

    var peak = 0;
    for (var i = 0; i < n; i++) {
      if (rx[i] > peak) peak = rx[i];
      if (tx[i] > peak) peak = tx[i];
    }
    if (!(peak > 0)) {
      ctx.fillStyle = 'rgba(255,255,255,0.26)';
      ctx.font = '12px ' + getComputedStyle(document.body).fontFamily;
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillText('当前无流量', cssW / 2, cssH / 2);
      setText(detail.peak, '峰值 —');
      return;
    }

    var slot = cssW / (HIST_POINTS - 1);
    var baseY = padT + h;

    function xAtFor(len) {
      var start = HIST_POINTS - len;
      return function (i) { return (start + i) * slot; };
    }
    function yAt(v) {
      return padT + h - h * Math.min(1, Math.max(0, v / peak));
    }

    // 先画上传（次要），再画下载（主色），避免主色被压住
    drawSeries(ctx, tx, xAtFor(tx.length), yAt, baseY, '#94a1b2', null);
    drawSeries(ctx, rx, xAtFor(rx.length), yAt, baseY, '#4d8df6', 'rgba(77,141,246,0.12)');

    // 末点标记
    if (rx.length >= 2) {
      var lx = xAtFor(rx.length)(rx.length - 1);
      var ly = yAt(rx[rx.length - 1]);
      ctx.beginPath();
      ctx.arc(lx, ly, 2, 0, Math.PI * 2);
      ctx.fillStyle = '#4d8df6';
      ctx.fill();
    }

    setText(detail.peak, '峰值 ' + fmtBps(peak));
  }

  function drawSeries(ctx, arr, xAt, yAt, baseY, color, fill) {
    if (!arr || arr.length < 2) return;
    var i;
    if (fill) {
      ctx.beginPath();
      ctx.moveTo(xAt(0), baseY);
      for (i = 0; i < arr.length; i++) ctx.lineTo(xAt(i), yAt(arr[i]));
      ctx.lineTo(xAt(arr.length - 1), baseY);
      ctx.closePath();
      ctx.fillStyle = fill;
      ctx.fill();
    }
    ctx.beginPath();
    for (i = 0; i < arr.length; i++) {
      var x = xAt(i);
      var y = yAt(arr[i]);
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.strokeStyle = color;
    ctx.lineWidth = 1.6;
    ctx.lineJoin = 'round';
    ctx.lineCap = 'round';
    ctx.stroke();
  }

  function redrawChart() {
    var inst = selectedInstance();
    if (inst) drawChart(inst);
  }

  /* ============================================================
   * 11. 下拉菜单（收纳次要操作）
   * ============================================================ */
  function menuItemsFor(inst) {
    return [
      { label: '编辑实例', onSelect: function () { openEditModal(inst); } },
      {
        label: isPaused(inst) ? '恢复自动登录' : '暂停自动登录',
        onSelect: function () { doAction(inst, isPaused(inst) ? 'enable' : 'disable'); }
      },
      { label: '查看日志', onSelect: function () { openLogModal(inst); } },
      { label: '导出诊断', onSelect: function () { exportDiag(); } },
      { sep: true },
      { label: '删除实例', danger: true, onSelect: function () { openDeleteModal(inst); } }
    ];
  }

  /**
   * 导出诊断包：走浏览器原生下载。
   * 不用 fetch + blob —— 那样服务端给的文件名会丢，手机 Safari 也不友好。
   */
  function exportDiag() {
    var a = document.createElement('a');
    a.href = '/api/diag?download=1';
    a.rel = 'noopener';
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
  }

  function openMenuFor(anchor) {
    var inst = selectedInstance();
    if (!inst) return;
    closeMenu();

    var layer = refs.menuLayer;
    clear(layer);
    show(layer, true);

    var box = el('div', { class: 'menu', role: 'menu', 'aria-label': '实例操作' });

    menuItemsFor(inst).forEach(function (item) {
      if (item.sep) {
        box.appendChild(el('div', { class: 'menu-sep', role: 'separator' }));
        return;
      }
      var b = el('button', {
        class: 'menu-item' + (item.danger ? ' menu-item--danger' : ''),
        type: 'button',
        role: 'menuitem',
        text: item.label
      });
      b.addEventListener('click', function () {
        closeMenu();
        item.onSelect();
      });
      box.appendChild(b);
    });

    layer.appendChild(box);

    var r = anchor.getBoundingClientRect();
    var bw = box.offsetWidth || 176;
    var bh = box.offsetHeight || 0;
    var left = r.right - bw;
    var top = r.bottom + 6;
    if (top + bh > window.innerHeight - 8) top = Math.max(8, r.top - bh - 6);
    left = Math.max(8, Math.min(left, window.innerWidth - bw - 8));
    box.style.left = Math.round(left) + 'px';
    box.style.top = Math.round(top) + 'px';

    anchor.setAttribute('aria-expanded', 'true');
    state.menu = { box: box, anchor: anchor };

    box.addEventListener('keydown', function (e) {
      var items = Array.prototype.slice.call(box.querySelectorAll('.menu-item'));
      var idx = items.indexOf(document.activeElement);
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        items[(idx + 1 + items.length) % items.length].focus();
      } else if (e.key === 'ArrowUp') {
        e.preventDefault();
        items[(idx - 1 + items.length) % items.length].focus();
      }
    });

    var first = box.querySelector('.menu-item');
    if (first) first.focus();
  }

  function closeMenu() {
    var m = state.menu;
    if (!m) return;
    state.menu = null;
    if (m.box && m.box.parentNode) m.box.parentNode.removeChild(m.box);
    show(refs.menuLayer, false);
    if (m.anchor) {
      m.anchor.setAttribute('aria-expanded', 'false');
      if (m.anchor.isConnected) m.anchor.focus();
    }
  }

  /* ============================================================
   * 12. 模态框框架
   * ============================================================ */
  function openModal(dialog, opts) {
    var o = opts || {};
    closeMenu();
    if (state.modal) closeModal(true);

    var layer = refs.modalLayer;
    var restore = document.activeElement;
    clear(layer);

    var shell = el('div', { class: 'modal-shell' }, dialog);
    if (o.wide) dialog.classList.add('modal--wide');
    layer.appendChild(shell);
    show(layer, true);

    dialog.setAttribute('role', 'dialog');
    dialog.setAttribute('aria-modal', 'true');

    state.modal = { layer: layer, shell: shell, dialog: dialog, opts: o, restore: restore };

    layer.onclick = function (e) {
      if (e.target !== layer) return;
      if (state.modal && state.modal.opts.locked) return;
      closeModal();
    };

    requestAnimationFrame(function () {
      var f = dialog.querySelector('[data-autofocus]') ||
              dialog.querySelector('input, select, button');
      if (f) f.focus();
    });
  }

  function closeModal(force) {
    var m = state.modal;
    if (!m) return;
    if (!force && m.opts.locked) return;
    if (typeof m.opts.onClose === 'function') m.opts.onClose();
    clear(m.layer);
    show(m.layer, false);
    m.layer.onclick = null;
    state.modal = null;
    stopLogRefresh();
    if (m.restore && m.restore.focus && m.restore.isConnected) {
      try { m.restore.focus(); } catch (e) { /* 节点已经不在文档里，忽略 */ }
    }
  }

  function lockModal(on) {
    if (state.modal) state.modal.opts.locked = !!on;
  }

  function trapTab(e) {
    if (!state.modal) return;
    var d = state.modal.dialog;
    var nodes = Array.prototype.slice
      .call(d.querySelectorAll('button, input, select, textarea, a[href], [tabindex]:not([tabindex="-1"])'))
      .filter(function (n) { return !n.disabled && n.offsetParent !== null; });
    if (!nodes.length) return;
    var first = nodes[0];
    var last = nodes[nodes.length - 1];
    if (e.shiftKey && document.activeElement === first) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && document.activeElement === last) {
      e.preventDefault();
      first.focus();
    }
  }

  function modalHead(title, opts) {
    var o = opts || {};
    var closeBtn = el('button', {
      class: 'icon-btn',
      type: 'button',
      'aria-label': '关闭对话框',
      title: '关闭',
      text: '×'
    });
    closeBtn.addEventListener('click', function () {
      if (o.locked && state.modal && state.modal.opts.locked) return;
      closeModal();
    });
    return el('div', { class: 'modal-head' }, [
      el('h2', { class: 'modal-title', id: o.id || 'modal-title', text: title }),
      closeBtn
    ]);
  }

  /* ============================================================
   * 13. 新建实例：三步渐进
   * ============================================================ */
  function openCreateModal() {
    closeMenu();

    var wiz = {
      step: 1,
      iface: '',
      name: '',
      nameTouched: false,
      account: '',
      password: '',
      busy: false
    };

    var list = adapters();
    var free = list.filter(function (a) { return a.usable; });

    var alertBox = el('div', { class: 'alert', role: 'alert', hidden: true });

    function stepItem(n, label) {
      return el('li', { dataset: { step: String(n) } }, [
        el('span', { class: 'step-num', 'aria-hidden': 'true', text: String(n) }),
        el('span', { class: 'step-label', text: label })
      ]);
    }

    var steps = el('ol', { class: 'steps' }, [
      stepItem(1, '选择网卡'),
      stepItem(2, '填写账号'),
      stepItem(3, '确认')
    ]);

    /* --- 第 1 步：网卡 --- */
    var ifaceSelect = el('select', { class: 'input', id: 'f-iface', 'data-autofocus': '' });
    if (!list.length) {
      ifaceSelect.appendChild(el('option', { value: '', text: '没有检测到网卡' }));
      ifaceSelect.disabled = true;
    } else {
      ifaceSelect.appendChild(el('option', { value: '', text: '请选择一块网卡…' }));
      list.forEach(function (a) {
        var opt = el('option', { value: a.name, text: adapterText(a) });
        if (!a.usable) opt.disabled = true;
        if (a.mac) opt.title = a.mac;
        ifaceSelect.appendChild(opt);
      });
    }
    ifaceSelect.addEventListener('change', function () {
      wiz.iface = ifaceSelect.value;
      clearFieldError('iface');
      if (!wiz.nameTouched) {
        wiz.name = wiz.iface;      // 默认用网卡名当实例名
      }
    });

    var ifaceHint = free.length
      ? '每个实例绑定一块网卡；已被占用的网卡置灰并标注归属。'
      : '当前没有空闲网卡：先删掉占用它的实例，或接入一块新网卡。';

    var pane1 = el('div', { class: 'pane', dataset: { step: '1' } }, [
      field({
        label: '上行网卡',
        control: ifaceSelect,
        hint: ifaceHint,
        errorFor: 'iface'
      })
    ]);

    /* --- 第 2 步：账号 --- */
    var nameInput = el('input', {
      class: 'input',
      id: 'f-name',
      type: 'text',
      maxlength: '32',
      autocomplete: 'off',
      placeholder: '例如 WAN 1（留空则用网卡名）'
    });
    nameInput.addEventListener('input', function () {
      wiz.name = nameInput.value;
      wiz.nameTouched = nameInput.value.trim() !== '';
    });

    var acctInput = el('input', {
      class: 'input',
      id: 'f-account',
      type: 'text',
      inputmode: 'numeric',
      maxlength: '32',
      autocomplete: 'username',
      placeholder: '校园网账号'
    });
    acctInput.addEventListener('input', function () {
      wiz.account = acctInput.value;
      clearFieldError('account');
    });

    var passInput = el('input', {
      class: 'input',
      id: 'f-password',
      type: 'password',
      maxlength: '64',
      autocomplete: 'new-password',
      placeholder: '可留空，稍后在「编辑实例」里设置'
    });
    passInput.addEventListener('input', function () { wiz.password = passInput.value; });

    var pane2 = el('div', { class: 'pane', dataset: { step: '2' }, hidden: true }, [
      field({
        label: '实例名称',
        optional: true,
        control: nameInput,
        hint: '侧栏列表与主区标题上显示的名字。',
        errorFor: 'name'
      }),
      field({
        label: '校园网账号',
        control: acctInput,
        hint: '一个账号只能出现在一个实例里——两路校园网必须两个账号。',
        errorFor: 'account'
      }),
      field({
        label: '密码',
        optional: true,
        control: passInput,
        hint: '密码只写不读：服务端不会回传，面板也不会显示。',
        errorFor: 'password'
      })
    ]);

    /* --- 第 3 步：确认 --- */
    var summary = el('dl', { class: 'summary' });
    var pane3 = el('div', { class: 'pane', dataset: { step: '3' }, hidden: true }, [
      summary,
      el('p', {
        class: 'summary-note',
        text: '创建后会立即启用并开始自动认证；想先只填配置，可以在创建后马上「暂停自动登录」。'
      })
    ]);

    function renderSummary() {
      clear(summary);
      var rows = [
        ['网卡', wiz.iface || '—'],
        ['名称', (wiz.name || '').trim() || wiz.iface || '—'],
        ['账号', wiz.account ? maskAccount(wiz.account) : '—'],
        ['密码', wiz.password ? '已填写' : '未填写']
      ];
      rows.forEach(function (r) {
        summary.appendChild(el('dt', { text: r[0] }));
        summary.appendChild(el('dd', { text: r[1] }));
      });
    }

    /* --- 底部按钮 --- */
    // 注意：这里必须是 type=button —— 唯一的 submit 按钮留给「下一步／创建实例」，
    // 否则输入框里按 Enter 会点到「取消」。
    var btnCancel = el('button', { class: 'btn btn--ghost', type: 'button', text: '取消' });
    btnCancel.addEventListener('click', function () {
      if (!wiz.busy) closeModal();
    });

    var btnPrev = el('button', { class: 'btn', type: 'button', text: '上一步', hidden: true });
    btnPrev.addEventListener('click', function () {
      if (wiz.busy) return;
      setStep(wiz.step - 1);
    });

    var btnNext = el('button', { class: 'btn btn--primary', type: 'submit', text: '下一步' });

    /* --- 表单与提交 --- */
    var form = el('form', { class: 'modal-form', novalidate: true }, [
      el('div', { class: 'modal-body' }, [alertBox, steps, pane1, pane2, pane3]),
      el('div', { class: 'modal-foot' }, [
        btnCancel,
        el('span', { class: 'spacer' }),
        btnPrev,
        btnNext
      ])
    ]);

    form.addEventListener('submit', function (e) {
      e.preventDefault();
      if (wiz.busy) return;
      if (wiz.step < 3) {
        if (advance()) return;
        return;
      }
      submit();
    });

    var dialog = el('div', { class: 'modal', 'aria-labelledby': 'modal-title' }, [
      modalHead('新建实例', { id: 'modal-title' }),
      form
    ]);

    openModal(dialog, {
      locked: false,
      onClose: function () { /* 没有需要清理的定时器 */ }
    });

    setStep(1);

    function setStep(n) {
      if (n < 1 || n > 3) return;
      wiz.step = n;
      [pane1, pane2, pane3].forEach(function (p) {
        show(p, Number(p.dataset.step) === n);
      });
      Array.prototype.forEach.call(steps.children, function (li) {
        var s = Number(li.dataset.step);
        li.classList.toggle('is-active', s === n);
        li.classList.toggle('is-done', s < n);
      });
      show(btnPrev, n > 1);
      setText(btnNext, n === 3 ? '创建实例' : '下一步');
      if (n === 3) renderSummary();
      var focusNode = n === 1 ? ifaceSelect : (n === 2 ? acctInput : btnNext);
      if (focusNode && focusNode.focus) focusNode.focus();
    }

    function advance() {
      if (wiz.step === 1) {
        if (!wiz.iface) {
          showFieldError('iface', '请选择一块网卡');
          ifaceSelect.focus();
          return false;
        }
        setStep(2);
        return true;
      }
      if (wiz.step === 2) {
        if (!wiz.account.trim()) {
          showFieldError('account', '请填写校园网账号');
          acctInput.focus();
          return false;
        }
        setStep(3);
        return true;
      }
      return false;
    }

    async function submit() {
      if (!wiz.iface) {
        setStep(1);
        showFieldError('iface', '请选择一块网卡');
        return;
      }
      if (!wiz.account.trim()) {
        setStep(2);
        showFieldError('account', '请填写校园网账号');
        return;
      }
      show(alertBox, false);
      setBusy(true);
      try {
        var res = await postJSON('/api/instance/add', {
          name: (wiz.name || '').trim() || wiz.iface,
          iface: wiz.iface,
          account: wiz.account.trim(),
          password: wiz.password
        });
        var newId = res && res.id ? res.id : '';
        lockModal(false);
        closeModal(true);
        if (newId) state.selectedId = newId;
        toast('已创建实例 ' + ((wiz.name || '').trim() || wiz.iface), 'ok');
        await refreshNow();
      } catch (err) {
        setBusy(false);
        handleServerError(err, { iface: 1, name: 2, account: 2, password: 2 });
      }
    }

    function setBusy(on) {
      wiz.busy = !!on;
      lockModal(on);
      btnNext.disabled = !!on;
      btnPrev.disabled = !!on;
      btnCancel.disabled = !!on;
      if (on) {
        setText(btnNext, '创建中…');
      } else {
        setText(btnNext, wiz.step === 3 ? '创建实例' : '下一步');
      }
    }

    function handleServerError(err, stepOf) {
      var field = err && err.field;
      if (field && stepOf[field]) {
        setStep(stepOf[field]);
        showFieldError(field, err.message);
        return;
      }
      // 只有错误码没有字段时，按 409 的常见原因给个提示，同时把原文放出来
      show(alertBox, true);
      setText(alertBox, err && err.message ? err.message : '创建失败');
    }

    function field(cfg) {
      var errNode = el('span', { class: 'field-error', dataset: { field: cfg.errorFor || '' } });
      var wrap = el('label', { class: 'field' }, [
        el('span', { class: 'field-label' }, [
          cfg.label,
          cfg.optional ? el('span', { class: 'field-optional', text: '（可选）' }) : null
        ]),
        cfg.control,
        cfg.hint ? el('span', { class: 'field-hint', text: cfg.hint }) : null,
        errNode
      ]);
      return wrap;
    }

    function showFieldError(name, msg) {
      var wrap = dialog.querySelector('[data-field="' + name + '"]');
      if (!wrap) {
        show(alertBox, true);
        setText(alertBox, msg);
        return;
      }
      wrap.textContent = msg;
      var box = wrap.closest('.field');
      if (box) box.classList.add('is-invalid');
    }

    function clearFieldError(name) {
      var wrap = dialog.querySelector('[data-field="' + name + '"]');
      if (!wrap) return;
      wrap.textContent = '';
      var box = wrap.closest('.field');
      if (box) box.classList.remove('is-invalid');
    }
  }

  /* ============================================================
   * 14. 编辑实例
   * ============================================================ */
  function openEditModal(inst) {
    closeMenu();

    var draft = { name: inst.name || '', iface: inst.iface || '', account: '', password: '' };
    var alertBox = el('div', { class: 'alert', role: 'alert', hidden: true });

    var list = adapters();
    var select = el('select', { class: 'input', id: 'e-iface', 'data-autofocus': '' });
    var hasCurrent = false;

    list.forEach(function (a) {
      var usable = a.usable || a.bound_to === inst.id;
      if (a.name === inst.iface) hasCurrent = true;
      var opt = el('option', { value: a.name, text: adapterText(a) });
      if (!usable) opt.disabled = true;
      select.appendChild(opt);
    });
    if (!hasCurrent && inst.iface) {
      // 当前网卡已从系统里消失：仍然显示出来，避免下拉“跳”到别的网卡
      select.insertBefore(
        el('option', { value: inst.iface, text: inst.iface + '（当前网卡，可能已移除）' }),
        select.firstChild
      );
    }
    if (!list.length) {
      select.appendChild(el('option', { value: inst.iface || '', text: inst.iface || '没有检测到网卡' }));
    }
    select.value = inst.iface || '';
    select.addEventListener('change', function () {
      draft.iface = select.value;
      clearFieldError('iface');
    });

    var nameInput = el('input', {
      class: 'input', id: 'e-name', type: 'text', maxlength: '32', autocomplete: 'off'
    });
    nameInput.value = inst.name || '';
    nameInput.addEventListener('input', function () { draft.name = nameInput.value; });

    var acctInput = el('input', {
      class: 'input', id: 'e-account', type: 'text', inputmode: 'numeric',
      maxlength: '32', autocomplete: 'username'
    });
    acctInput.placeholder = '留空表示不修改（当前 ' + maskAccount(inst.account) + '）';
    acctInput.addEventListener('input', function () {
      draft.account = acctInput.value;
      clearFieldError('account');
    });

    var passInput = el('input', {
      class: 'input', id: 'e-password', type: 'password',
      maxlength: '64', autocomplete: 'new-password', placeholder: '留空表示不修改'
    });
    passInput.addEventListener('input', function () { draft.password = passInput.value; });

    function field(cfg) {
      var errNode = el('span', { class: 'field-error', dataset: { field: cfg.errorFor || '' } });
      return el('label', { class: 'field' }, [
        el('span', { class: 'field-label' }, [
          cfg.label,
          cfg.optional ? el('span', { class: 'field-optional', text: '（可选）' }) : null
        ]),
        cfg.control,
        cfg.hint ? el('span', { class: 'field-hint', text: cfg.hint }) : null,
        errNode
      ]);
    }

    var btnCancel = el('button', { class: 'btn btn--ghost', type: 'button', text: '取消' });
    btnCancel.addEventListener('click', function () { if (!saving) closeModal(); });

    var btnSave = el('button', { class: 'btn btn--primary', type: 'submit', text: '保存修改' });

    var form = el('form', { class: 'modal-form', novalidate: true }, [
      el('div', { class: 'modal-body' }, [
        alertBox,
        field({
          label: '实例名称', optional: true, control: nameInput,
          hint: '改名不影响认证，只是显示用。', errorFor: 'name'
        }),
        field({
          label: '上行网卡', control: select,
          hint: '换网卡等于换线路；已占用的网卡在列表里置灰。', errorFor: 'iface'
        }),
        field({
          label: '校园网账号', optional: true, control: acctInput,
          hint: '只有填写才会修改。一个账号只能属于一个实例。', errorFor: 'account'
        }),
        field({
          label: '密码', optional: true, control: passInput,
          hint: '只有填写才会修改；服务端不会回传旧密码。', errorFor: 'password'
        })
      ]),
      el('div', { class: 'modal-foot' }, [
        btnCancel,
        el('span', { class: 'spacer' }),
        btnSave
      ])
    ]);

    var saving = false;

    form.addEventListener('submit', async function (e) {
      e.preventDefault();
      if (saving) return;

      var body = { id: inst.id };
      var name = (draft.name || '').trim();
      if (name && name !== (inst.name || '')) body.name = name;
      if (draft.iface && draft.iface !== (inst.iface || '')) body.iface = draft.iface;
      if ((draft.account || '').trim()) body.account = draft.account.trim();
      if (draft.password) body.password = draft.password;

      if (Object.keys(body).length === 1) {
        toast('没有需要保存的改动', 'warn');
        return;
      }

      saving = true;
      lockModal(true);
      btnSave.disabled = true;
      btnCancel.disabled = true;
      setText(btnSave, '保存中…');

      try {
        await postJSON('/api/instance/update', body);
        lockModal(false);
        closeModal(true);
        toast('已保存 ' + (body.name || inst.name || inst.id), 'ok');
        await refreshNow();
      } catch (err) {
        saving = false;
        setBusyOff();
        var fieldName = err && err.field;
        if (fieldName && dialog.querySelector('[data-field="' + fieldName + '"]')) {
          showFieldError(fieldName, err.message);
        } else {
          show(alertBox, true);
          setText(alertBox, err && err.message ? err.message : '保存失败');
        }
      }
    });

    function setBusyOff() {
      lockModal(false);
      btnSave.disabled = false;
      btnCancel.disabled = false;
      setText(btnSave, '保存修改');
    }

    function showFieldError(name, msg) {
      var node = dialog.querySelector('[data-field="' + name + '"]');
      if (node) {
        node.textContent = msg;
        var box = node.closest('.field');
        if (box) box.classList.add('is-invalid');
      }
    }

    function clearFieldError(name) {
      var node = dialog.querySelector('[data-field="' + name + '"]');
      if (!node) return;
      node.textContent = '';
      var box = node.closest('.field');
      if (box) box.classList.remove('is-invalid');
    }

    var dialog = el('div', { class: 'modal', 'aria-labelledby': 'modal-title' }, [
      modalHead('编辑实例', { id: 'modal-title' }),
      form
    ]);

    openModal(dialog, { onClose: function () {} });
  }

  /* ============================================================
   * 15. 删除确认
   * ============================================================ */
  function openDeleteModal(inst) {
    closeMenu();

    var btnCancel = el('button', { class: 'btn btn--ghost', type: 'button', text: '取消', 'data-autofocus': '' });
    btnCancel.addEventListener('click', function () { if (!removing) closeModal(); });

    var btnRemove = el('button', { class: 'btn btn--danger', type: 'button', text: '删除实例' });

    var body = el('div', { class: 'modal-body' }, [
      el('p', { class: 'confirm-text' }, [
        '确定删除实例 ',
        el('strong', { text: inst.name || inst.id }),
        ' 吗？'
      ]),
      el('p', {
        class: 'summary-note',
        text: '删除会立即结束该实例的会话（不向门户发送注销），并从配置里移除这条实例；网卡随即释放，可以分配给别的实例。此操作不可撤销。'
      })
    ]);

    var removing = false;

    btnRemove.addEventListener('click', async function () {
      if (removing) return;
      removing = true;
      lockModal(true);
      btnRemove.disabled = true;
      btnCancel.disabled = true;
      setText(btnRemove, '删除中…');
      try {
        await postJSON('/api/instance/remove', { id: inst.id });
        lockModal(false);
        closeModal(true);
        if (state.selectedId === inst.id) state.selectedId = null;
        toast('已删除实例 ' + (inst.name || inst.id), 'ok');
        await refreshNow();
      } catch (err) {
        removing = false;
        lockModal(false);
        btnRemove.disabled = false;
        btnCancel.disabled = false;
        setText(btnRemove, '删除实例');
        toast(err && err.message ? err.message : '删除失败', 'bad');
      }
    });

    var dialog = el('div', { class: 'modal', 'aria-labelledby': 'modal-title' }, [
      modalHead('删除实例', { id: 'modal-title' }),
      body,
      el('div', { class: 'modal-foot' }, [
        el('span', { class: 'spacer' }),
        btnCancel,
        btnRemove
      ])
    ]);

    openModal(dialog, {});
  }

  /* ============================================================
   * 16. 日志面板
   * ============================================================ */
  /* 顶层 log_path：只在服务端给了值时才显示一行「日志文件」，供用户去找完整日志 */
  function logPathHint() {
    var p = (state.view && state.view.log_path) || '';
    if (!p) return null;
    return el('p', { class: 'log-path', text: '日志文件：' + p });
  }

  function openLogModal(inst) {
    closeMenu();
    stopLogRefresh();

    logView = el('pre', { class: 'log', tabindex: '0', 'aria-label': '实例日志', text: '加载中…' });
    logStatus = el('span', { class: 'log-status', text: '' });

    var btnRefresh = el('button', { class: 'btn', type: 'button', text: '刷新' });
    btnRefresh.addEventListener('click', function () { refreshLog(inst.id, true); });

    var btnClose = el('button', { class: 'btn btn--primary', type: 'button', text: '关闭' });
    btnClose.addEventListener('click', function () { closeModal(); });

    var dialog = el('div', { class: 'modal modal--wide', 'aria-labelledby': 'modal-title' }, [
      modalHead('日志 · ' + (inst.name || inst.id), { id: 'modal-title' }),
      el('div', { class: 'modal-body' }, [
        logView,
        logPathHint()
      ]),
      el('div', { class: 'modal-foot' }, [
        logStatus,
        el('span', { class: 'spacer' }),
        btnRefresh,
        btnClose
      ])
    ]);

    openModal(dialog, { wide: true, onClose: stopLogRefresh });
    refreshLog(inst.id, false);
    scheduleLog(inst.id);
  }

  async function refreshLog(id, manual) {
    if (!logView) return;
    try {
      var text = await loadLog(id, 200);
      if (!logView) return;
      var atBottom = logView.scrollHeight - logView.scrollTop - logView.clientHeight < 24;
      logView.textContent = text && text.trim() ? text : '（暂无日志）';
      if (atBottom) logView.scrollTop = logView.scrollHeight;
      setText(logStatus, '已更新 ' + nowClock());
    } catch (err) {
      setText(logStatus, (manual ? '刷新失败：' : '读取失败：') + (err.message || '未知错误'));
    }
  }

  function scheduleLog(id) {
    state.logId = id;
    clearTimeout(state.logTimer);
    state.logTimer = setTimeout(function () {
      if (!state.modal || state.logId !== id) return;
      refreshLog(id, false);
      scheduleLog(id);
    }, LOG_REFRESH_MS);
  }

  function stopLogRefresh() {
    clearTimeout(state.logTimer);
    state.logTimer = 0;
    state.logId = null;
    logView = null;
    logStatus = null;
  }

  /* ============================================================
   * 17. 写操作
   * ============================================================ */
  function onPrimaryClick() {
    var inst = selectedInstance();
    if (!inst || state.busy) return;
    doAction(inst, primaryAction(inst).action);
  }

  async function doAction(inst, action) {
    if (!inst || state.busy) return;

    var map = {
      login: ['/api/instance/login', { id: inst.id }],
      logout: ['/api/instance/logout', { id: inst.id }],
      enable: ['/api/instance/enable', { id: inst.id, enabled: true }],
      disable: ['/api/instance/enable', { id: inst.id, enabled: false }]
    };
    var job = map[action];
    if (!job) return;

    state.busy = { id: inst.id, action: action };
    updatePrimary(inst);

    try {
      var res = await postJSON(job[0], job[1]);
      state.busy = null;
      await refreshNow();
      // A disconnect can stop our own login without ending a session that
      // somebody else created; the server says so in `note`, and that truth is
      // more useful than a green "已断开,自动登录已暂停".
      var said = res && res.note ? res.note : '';
      toast(said || ACTION_DONE[action] || '已完成', res && res.ended === false ? 'warn' : 'ok');
    } catch (err) {
      state.busy = null;
      var cur = selectedInstance();
      if (cur) updatePrimary(cur);
      if (err.retryIn > 0) {
        toast(err.message + '（' + err.retryIn + ' 秒后可再试）', 'warn');
      } else {
        toast(err.message || '操作失败', 'bad');
      }
    }
  }

  function selectInstance(id) {
    if (state.selectedId === id) return;
    state.selectedId = id;
    renderSidebar();
    renderMain();
  }

  /* ============================================================
   * 18. 轻提示
   * ============================================================ */
  function toast(msg, tone) {
    var node = el('div', { class: 'toast toast--' + (tone || 'ok'), role: 'status' }, [
      el('span', { class: 'toast-dot', 'aria-hidden': 'true' }),
      el('span', { class: 'toast-text', text: msg })
    ]);
    refs.toasts.appendChild(node);
    while (refs.toasts.children.length > 3) {
      refs.toasts.removeChild(refs.toasts.firstChild);
    }
    var kill = function () {
      if (node.parentNode) node.parentNode.removeChild(node);
    };
    node.addEventListener('click', kill);
    setTimeout(kill, 4200);
  }

  /* ============================================================
   * 19. 状态应用与轮询
   * ============================================================ */
  function renderAll() {
    renderTopbar();
    renderSidebar();
    renderMain();
  }

  function applyState(data) {
    state.view = data;
    var list = (data && Array.isArray(data.instances)) ? data.instances : [];
    if (!state.selectedId || !instanceById(state.selectedId)) {
      state.selectedId = list.length ? list[0].id : null;
    }
    renderAll();
  }

  function onPollOk(data) {
    state.fails = 0;
    state.reachable = true;
    state.lastOkAt = Date.now();
    state.lastErr = '';
    applyState(data);
  }

  function onPollFail(err) {
    // 401 已经由 request() 交给 onSessionLost（回登录屏），这里不要再画成「离线」——
    // 那会把「会话过期」误导成「服务端挂了」。
    if (err && err.status === 401) return;
    state.fails += 1;
    state.reachable = false;
    state.lastErr = (err && err.name === 'AbortError')
      ? '请求超时'
      : ((err && err.message) || '无法连接面板');
    // 关键：保留上一次的数据，只更新顶栏并（在从未取到状态时）换掉主区
    renderTopbar();
    if (!state.view) renderMain();
  }

  async function tick() {
    if (gate.mode !== 'panel') return;
    try {
      onPollOk(await loadState());
    } catch (err) {
      onPollFail(err);
    }
    scheduleNext();
  }

  async function refreshNow() {
    if (gate.mode !== 'panel') return;
    try {
      onPollOk(await loadState());
    } catch (err) {
      onPollFail(err);
    }
  }

  function nextDelay() {
    var base = document.hidden ? POLL_HIDDEN_MS : POLL_VISIBLE_MS;
    if (state.fails <= 0) return base;
    return Math.min(POLL_BACKOFF_MAX_MS, base * Math.pow(2, Math.min(state.fails, 3)));
  }

  function scheduleNext() {
    clearTimeout(pollTimer);
    if (gate.mode !== 'panel') return;
    pollTimer = setTimeout(tick, nextDelay());
  }

  function onVisibilityChange() {
    if (gate.mode !== 'panel') return;
    clearTimeout(pollTimer);
    if (document.hidden) scheduleNext();
    else tick();
  }

  /* ============================================================
   * 20. 登录门（会话 · 首次设置 · 登录 · 退出）
   *
   * 进入面板前先问一次 GET /api/session：
   *   authenticated            → 进面板
   *   needs_setup + localhost  → 首次设置密码
   *   needs_setup + 远程       → 说明屏（只能在 127.0.0.1 设）
   *   其余                     → 登录屏
   * 任何业务端点回 401 一律回登录屏，不再显示「离线」。
   * ============================================================ */
  function gateVisible(mode) {
    gate.mode = mode;
    // data-screen 是唯一开关：gate 期间隐藏 .app，避免 401 时闪一下空面板
    document.body.setAttribute('data-screen', mode === 'panel' ? 'panel' : 'gate');
    show(refs.gate, mode !== 'panel');
    show(refs.gateBoot, mode === 'boot');
    show(refs.gateLogin, mode === 'login');
    show(refs.gateSetup, mode === 'setup');
    show(refs.gateBlocked, mode === 'blocked');
    if (mode !== 'panel') {
      state.view = null;
      state.reachable = true;
      state.fails = 0;
    }
  }

  function gateAlert(node, msg, tone) {
    if (!node) return;
    setText(node, msg || '');
    if (msg && tone) node.dataset.tone = tone;
    else delete node.dataset.tone;
    show(node, !!msg);
  }

  function gateFieldError(node, msg) {
    if (!node) return;
    setText(node, msg || '');
    show(node, !!msg);
    var field = node.closest('.field');
    if (field) setClass(field, msg ? 'field is-invalid' : 'field');
  }

  function setGateBusy(on, btn, busyText, idleText) {
    gate.busy = on;
    if (!btn) return;
    btn.disabled = on;
    setText(btn, on ? busyText : idleText);
  }

  function cooldownLeft() {
    if (!gate.retryAt) return 0;
    return Math.max(0, Math.ceil((gate.retryAt - Date.now()) / 1000));
  }

  function stopCooldown() {
    gate.retryAt = 0;
    clearTimeout(gate.cooldown);
    gate.cooldown = 0;
    if (refs.loginSubmit) {
      refs.loginSubmit.disabled = false;
      setText(refs.loginSubmit, GATE_LABEL.login);
    }
  }

  function tickCooldown() {
    var left = cooldownLeft();
    if (left <= 0) {
      stopCooldown();
      gateAlert(refs.loginAlert, '');
      return;
    }
    refs.loginSubmit.disabled = true;
    setText(refs.loginSubmit, '请稍候 ' + left + ' 秒');
    gate.cooldown = setTimeout(tickCooldown, 1000);
  }

  function startCooldown(sec, msg) {
    clearTimeout(gate.cooldown);
    gate.retryAt = Date.now() + Math.max(1, sec) * 1000;
    gateAlert(refs.loginAlert, (msg ? msg + '，' : '') + '请 ' + Math.max(1, sec) + ' 秒后再试');
    tickCooldown();
  }

  function showLogin(notice) {
    stopCooldown();
    gateFieldError(refs.loginError, '');
    gateAlert(refs.loginAlert, notice || '', 'info');
    show(refs.gateRetry, false);
    refs.loginUser.value = gate.user || 'admin';
    gateVisible('login');
    setTimeout(function () {
      if (gate.mode === 'login') refs.loginPassword.focus();
    }, 30);
  }

  function showBlocked() {
    var port = location.port || '8765';
    setText(refs.blockedUrl, 'http://127.0.0.1:' + port + '/');
    gateVisible('blocked');
    refs.gateCard.focus();
  }

  async function bootGate() {
    gateVisible('boot');
    var s;
    try {
      s = await loadSession();
    } catch (err) {
      // 服务端连不上：仍给登录屏 + 明确的「重新连接」，不留白屏
      showLogin('');
      gateAlert(refs.loginAlert, '无法连接控制面板：' + ((err && err.message) || '网络错误'));
      show(refs.gateRetry, true);
      return;
    }
    if (s && s.authenticated) {
      gate.user = s.user || 'admin';
      enterPanel();
      return;
    }
    gate.user = 'admin';
    if (s && s.needs_setup) {
      if (s.localhost) {
        gateAlert(refs.setupAlert, '');
        gateFieldError(refs.setupError, '');
        gateFieldError(refs.setupConfirmError, '');
        refs.setupUser.value = 'admin';
        gateVisible('setup');
        setTimeout(function () {
          if (gate.mode === 'setup') refs.setupPassword.focus();
        }, 30);
      } else {
        showBlocked();
      }
      return;
    }
    showLogin('');
  }

  function enterPanel() {
    stopCooldown();
    gateVisible('panel');
    state.view = null;
    state.selectedId = null;
    state.fails = 0;
    state.reachable = true;
    state.sidebarSig = '';
    state.detailSig = '';
    refs.rows = new Map();
    clear(refs.list);
    renderAll();
    tick();
  }

  function leavePanel(notice) {
    clearTimeout(pollTimer);
    clearTimeout(state.logTimer);
    state.logTimer = 0;
    state.logId = null;
    if (state.modal) closeModal(true);
    closeMenu();
    state.view = null;
    state.selectedId = null;
    state.sidebarSig = '';
    state.detailSig = '';
    refs.rows = new Map();
    clear(refs.list);
    showLogin(notice);
  }

  // request() 里任何业务端点 401 都会走到这里
  function onSessionLost() {
    if (gate.mode !== 'panel') return;
    leavePanel('会话已过期，请重新登录');
  }

  async function onLoginSubmit(e) {
    e.preventDefault();
    if (gate.busy || cooldownLeft() > 0) return;
    var user = (refs.loginUser.value || '').trim() || 'admin';
    var pass = refs.loginPassword.value;
    gateAlert(refs.loginAlert, '');
    gateFieldError(refs.loginError, '');
    if (!pass) {
      gateFieldError(refs.loginError, '请输入密码');
      refs.loginPassword.focus();
      return;
    }
    setGateBusy(true, refs.loginSubmit, GATE_LABEL.loginBusy, GATE_LABEL.login);
    try {
      var data = await postJSON('/api/session', { user: user, password: pass }, { gateSafe: true });
      gate.user = (data && data.user) || user;
      refs.loginPassword.value = '';
      enterPanel();
    } catch (err) {
      if (err.status === 429) {
        startCooldown(err.retryIn || 120, '密码错误次数过多');
      } else if (err.status === 401 || err.field === 'password') {
        gateFieldError(refs.loginError, '用户名或密码错误');
      } else {
        gateAlert(refs.loginAlert, err.message || '登录失败');
      }
      try { refs.loginPassword.select(); } catch (ignore) {}
    } finally {
      gate.busy = false;
      if (cooldownLeft() <= 0) {
        refs.loginSubmit.disabled = false;
        setText(refs.loginSubmit, GATE_LABEL.login);
      }
    }
  }

  async function onSetupSubmit(e) {
    e.preventDefault();
    if (gate.busy) return;
    var user = (refs.setupUser.value || '').trim() || 'admin';
    var p1 = refs.setupPassword.value;
    var p2 = refs.setupConfirm.value;
    gateAlert(refs.setupAlert, '');
    gateFieldError(refs.setupError, '');
    gateFieldError(refs.setupConfirmError, '');
    if (p1.length < 6) {
      gateFieldError(refs.setupError, '密码至少 6 位');
      refs.setupPassword.focus();
      return;
    }
    if (p1 !== p2) {
      gateFieldError(refs.setupConfirmError, '两次输入的密码不一致');
      refs.setupConfirm.focus();
      return;
    }
    setGateBusy(true, refs.setupSubmit, GATE_LABEL.setupBusy, GATE_LABEL.setup);
    try {
      await postJSON('/api/setup', { user: user, password: p1 }, { gateSafe: true });
      // 首设成功服务端会直接下发会话 cookie，不用再登录一次
      gate.user = user;
      refs.setupPassword.value = '';
      refs.setupConfirm.value = '';
      enterPanel();
    } catch (err) {
      if (err.status === 409) {
        gate.user = user;
        showLogin('面板已经有密码了，请直接登录');
        return;
      }
      if (err.field === 'password') gateFieldError(refs.setupError, err.message);
      else gateAlert(refs.setupAlert, err.message || '设置失败');
    } finally {
      gate.busy = false;
      refs.setupSubmit.disabled = false;
      setText(refs.setupSubmit, GATE_LABEL.setup);
    }
  }

  async function onLogoutClick() {
    if (gate.busy || gate.mode !== 'panel') return;
    gate.busy = true;
    try {
      await postJSON('/api/session/logout', {}, { gateSafe: true });
    } catch (ignore) {
      // 退出失败也回登录屏：cookie 可能已经不在服务端了
    }
    gate.busy = false;
    leavePanel('已退出登录');
  }

  function bindGate() {
    refs.gateLogin.addEventListener('submit', onLoginSubmit);
    refs.gateSetup.addEventListener('submit', onSetupSubmit);
    refs.btnLogout.addEventListener('click', onLogoutClick);
    refs.gateRetry.addEventListener('click', function () { bootGate(); });

    refs.loginPassword.addEventListener('input', function () {
      gateFieldError(refs.loginError, '');
      gateAlert(refs.loginAlert, '');
    });
    refs.loginUser.addEventListener('input', function () {
      gateFieldError(refs.loginError, '');
    });
    refs.setupPassword.addEventListener('input', function () {
      gateFieldError(refs.setupError, '');
      gateAlert(refs.setupAlert, '');
    });
    refs.setupConfirm.addEventListener('input', function () {
      gateFieldError(refs.setupConfirmError, '');
    });
  }

  /* ============================================================
   * 21. 启动
   * ============================================================ */
  function cacheRefs() {
    refs.globalDot = document.getElementById('global-dot');
    refs.globalText = document.getElementById('global-text');
    refs.totalRx = document.getElementById('total-rx');
    refs.totalTx = document.getElementById('total-tx');
    refs.connChip = document.getElementById('conn-chip');
    refs.versionChip = document.getElementById('version-chip');
    refs.globalError = document.getElementById('global-error');
    refs.btnNew = document.getElementById('btn-new');
    refs.list = document.getElementById('inst-list');
    refs.count = document.getElementById('instance-count');
    refs.sidebarEmpty = document.getElementById('sidebar-empty');
    refs.foot = document.getElementById('sidebar-foot');
    refs.main = document.getElementById('main');
    refs.menuLayer = document.getElementById('menu-layer');
    refs.modalLayer = document.getElementById('modal-layer');
    refs.toasts = document.getElementById('toast-layer');
    refs.btnLogout = document.getElementById('btn-logout');
    // 登录门
    refs.gate = document.getElementById('gate');
    refs.gateCard = document.getElementById('gate-card');
    refs.gateBoot = document.getElementById('gate-boot');
    refs.gateLogin = document.getElementById('gate-login');
    refs.gateSetup = document.getElementById('gate-setup');
    refs.gateBlocked = document.getElementById('gate-blocked');
    refs.gateRetry = document.getElementById('gate-retry');
    refs.loginUser = document.getElementById('login-user');
    refs.loginPassword = document.getElementById('login-password');
    refs.loginError = document.getElementById('login-error');
    refs.loginAlert = document.getElementById('login-alert');
    refs.loginSubmit = document.getElementById('login-submit');
    refs.setupUser = document.getElementById('setup-user');
    refs.setupPassword = document.getElementById('setup-password');
    refs.setupConfirm = document.getElementById('setup-confirm');
    refs.setupError = document.getElementById('setup-error');
    refs.setupConfirmError = document.getElementById('setup-confirm-error');
    refs.setupAlert = document.getElementById('setup-alert');
    refs.setupSubmit = document.getElementById('setup-submit');
    refs.blockedUrl = document.getElementById('blocked-url');
    refs.rows = new Map();
  }

  function bindStatic() {
    refs.btnNew.addEventListener('click', openCreateModal);

    refs.list.addEventListener('click', function (e) {
      var btn = e.target.closest('.inst-row');
      if (!btn || !btn.dataset.id) return;
      selectInstance(btn.dataset.id);
    });

    refs.list.addEventListener('scroll', updateStripFade, { passive: true });

    refs.menuLayer.addEventListener('click', function (e) {
      if (e.target === refs.menuLayer) closeMenu();
    });

    window.addEventListener('resize', redrawChart);
    window.addEventListener('resize', updateStripFade);

    // 容器宽度变化（旋转屏幕、折叠面板、窗口拖拽）时重绘，避免 canvas 被拉伸变形。
    // 观察 #main 而不是 canvas 本身：主区重建时 canvas 会换新节点，而 #main 始终存在。
    if (typeof ResizeObserver === 'function' && refs.main) {
      new ResizeObserver(function () { redrawChart(); }).observe(refs.main);
    }

    document.addEventListener('keydown', function (e) {
      if (e.key === 'Escape') {
        if (state.menu) {
          var anchor = state.menu.anchor;
          closeMenu();
          if (anchor && anchor.isConnected) anchor.focus();
          e.preventDefault();
          return;
        }
        if (state.modal) {
          if (!state.modal.opts.locked) {
            closeModal();
            e.preventDefault();
          }
          return;
        }
      }
      if (e.key === 'Tab' && state.modal) trapTab(e);
    });

    document.addEventListener('visibilitychange', onVisibilityChange);
  }

  function init() {
    cacheRefs();
    bindStatic();
    bindGate();
    // 先问会话：未登录只看登录门，面板连骨架都不进（data-screen 在 HTML 里已置 gate）
    bootGate();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();