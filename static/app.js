(function () {
  "use strict";

  var loginSection = document.getElementById("login");
  var panel = document.getElementById("panel");
  var loginForm = document.getElementById("login-form");
  var loginError = document.getElementById("login-error");
  var statusLine = document.getElementById("status");
  var refreshButton = document.getElementById("refresh");
  var logoutButton = document.getElementById("logout");

  function showLogin(message) {
    loginSection.hidden = false;
    panel.hidden = true;
    loginError.textContent = message || "";
  }

  function cell(text, className) {
    var td = document.createElement("td");
    td.textContent = text;
    if (className) td.className = className;
    return td;
  }

  function pct(value) {
    return (Number(value || 0) * 100).toFixed(1) + "%";
  }

  function money(value) {
    return "$" + Number(value || 0).toFixed(6);
  }

  function barRow(label, fraction, text, kind) {
    var row = document.createElement("div");
    row.className = "bar-row";
    var name = document.createElement("span");
    name.className = "bar-label";
    name.textContent = label;
    var track = document.createElement("span");
    track.className = "bar-track";
    var fill = document.createElement("span");
    fill.className = "bar-fill" + (kind ? " " + kind : "");
    var width = Math.max(0, Math.min(1, Number(fraction) || 0)) * 100;
    fill.style.width = width.toFixed(1) + "%";
    track.appendChild(fill);
    var value = document.createElement("span");
    value.className = "bar-value";
    value.textContent = text;
    row.appendChild(name);
    row.appendChild(track);
    row.appendChild(value);
    return row;
  }

  function formatHealth(backend) {
    if (backend.last_check_ms === null || backend.last_check_ms === undefined) {
      return "not checked yet";
    }
    var time = new Date(backend.last_check_ms).toLocaleTimeString();
    var result = backend.last_check_ok ? "ok" : "failed";
    var ms = backend.last_check_latency_ms === null ? "?" : backend.last_check_latency_ms;
    return time + " " + result + " (" + ms + " ms)";
  }

  function statFor(stats, name) {
    var list = (stats && stats.backends) || [];
    for (var i = 0; i < list.length; i++) {
      if (list[i].name === name) return list[i];
    }
    return { requests_per_minute: 0, errors: 0, error_rate: 0, traffic_share: 0, avg_latency_ms: 0 };
  }

  function renderQueue(queue) {
    var box = document.getElementById("queue-bars");
    box.textContent = "";
    var activeMax = Math.max(1, queue.max_concurrent);
    var waitMax = Math.max(1, queue.queue_size);
    box.appendChild(barRow("Running now", queue.active / activeMax, queue.active + " of " + queue.max_concurrent));
    box.appendChild(barRow("Waiting", queue.waiting / waitMax, queue.waiting + " of " + queue.queue_size));
    document.getElementById("queue").textContent =
      "Running now: " + queue.active + " of " + queue.max_concurrent +
      ". Waiting in queue: " + queue.waiting + " of " + queue.queue_size + ".";
  }

  function renderBackends(backends, stats) {
    var body = document.getElementById("backends");
    body.textContent = "";
    backends.forEach(function (b) {
      var st = statFor(stats, b.name);
      var tr = document.createElement("tr");
      tr.appendChild(cell(b.name));
      var stateText = b.state;
      if (b.state === "open") stateText += " (retry in " + b.open_remaining_ms + " ms)";
      var stateClass = b.state === "closed" ? "good" : (b.state === "open" ? "bad" : "warn");
      tr.appendChild(cell(stateText, stateClass));
      tr.appendChild(cell(st.avg_latency_ms + " ms (last 60 s)"));
      tr.appendChild(cell(b.rolling_latency_ms + " ms (last " + b.latency_samples + ")"));
      tr.appendChild(cell(String(st.requests_per_minute)));
      tr.appendChild(cell(pct(st.error_rate), st.error_rate > 0 ? "bad" : ""));
      tr.appendChild(cell(pct(st.traffic_share)));
      tr.appendChild(cell(formatHealth(b)));
      tr.appendChild(cell(b.failures + " of " + b.max_failures));
      tr.appendChild(cell(String(b.breaker_opens)));
      tr.appendChild(cell(String(b.health_failures_total || 0)));
      body.appendChild(tr);
    });
  }

  function renderTraffic(stats, backends) {
    var box = document.getElementById("traffic-bars");
    box.textContent = "";
    var list = (stats && stats.backends) || [];
    if (list.length === 0) {
      box.textContent = "No traffic yet.";
      return;
    }
    list.forEach(function (st) {
      var known = backends.some(function (b) { return b.name === st.name; });
      if (!known && st.requests_per_minute === 0) return;
      box.appendChild(barRow(st.name + " requests / min", Math.min(1, st.requests_per_minute / 20), String(st.requests_per_minute)));
      box.appendChild(barRow(st.name + " error rate", st.error_rate, pct(st.error_rate), st.error_rate > 0 ? "bad" : "good"));
      box.appendChild(barRow(st.name + " traffic split", st.traffic_share, pct(st.traffic_share)));
    });
  }

  function renderUsageTable(bodyId, rows, nameKey) {
    var body = document.getElementById(bodyId);
    body.textContent = "";
    if (!rows || rows.length === 0) {
      var tr = document.createElement("tr");
      var td = cell("No usage recorded yet.");
      td.colSpan = 6;
      tr.appendChild(td);
      body.appendChild(tr);
      return;
    }
    var maxCost = 0;
    rows.forEach(function (r) { maxCost = Math.max(maxCost, Number(r.cost_usd || 0)); });
    rows.forEach(function (r) {
      var tr = document.createElement("tr");
      tr.appendChild(cell(r[nameKey]));
      tr.appendChild(cell(String(r.requests)));
      tr.appendChild(cell(String(r.tokens_in)));
      tr.appendChild(cell(String(r.tokens_out)));
      tr.appendChild(cell(money(r.cost_usd)));
      var td = document.createElement("td");
      td.className = "barcell";
      td.appendChild(barRow("", maxCost > 0 ? Number(r.cost_usd) / maxCost : 0, ""));
      tr.appendChild(td);
      body.appendChild(tr);
    });
  }

  function renderDays(days) {
    var body = document.getElementById("usage-days");
    body.textContent = "";
    if (!days || days.length === 0) {
      var tr = document.createElement("tr");
      var td = cell("No usage recorded yet.");
      td.colSpan = 5;
      tr.appendChild(td);
      body.appendChild(tr);
      return;
    }
    days.forEach(function (d) {
      var tr = document.createElement("tr");
      tr.appendChild(cell(d.day));
      tr.appendChild(cell(String(d.requests)));
      tr.appendChild(cell(String(d.tokens_in)));
      tr.appendChild(cell(String(d.tokens_out)));
      tr.appendChild(cell(money(d.cost_usd)));
      body.appendChild(tr);
    });
  }

  function formatReset(ms) {
    var diff = Math.max(0, Number(ms) - Date.now());
    var s = Math.ceil(diff / 1000);
    return new Date(Number(ms)).toLocaleTimeString() + " (in " + s + " s)";
  }

  function renderLimits(limits) {
    var body = document.getElementById("limits");
    body.textContent = "";
    (limits || []).forEach(function (l) {
      var tr = document.createElement("tr");
      tr.appendChild(cell(l.key));
      tr.appendChild(cell(String(l.limits.requests_per_minute)));
      tr.appendChild(cell(String(l.limits.tokens_per_minute)));
      tr.appendChild(cell(String(l.limits.daily_token_quota)));
      tr.appendChild(cell(String(l.used_requests)));
      tr.appendChild(cell(String(l.used_tokens)));
      tr.appendChild(cell(String(l.used_daily_tokens)));
      tr.appendChild(cell(formatReset(l.minute_reset_at_ms)));
      tr.appendChild(cell(formatReset(l.day_reset_at_ms)));
      body.appendChild(tr);
    });
  }

  function formatReason(d) {
    var parts = [];
    if (d.rate_limited) parts.push("rate limited");
    parts.push(d.reason || "");
    (d.skipped || []).forEach(function (s) {
      parts.push("skip " + s.backend + ": " + s.reason);
    });
    (d.attempts || []).forEach(function (a) {
      var label = a.outcome === "success" ? "ok" : a.outcome;
      parts.push(a.backend + " " + label + " (" + a.latency_ms + " ms): " + a.reason);
    });
    return parts.filter(Boolean).join(" | ");
  }

  function formatTime(ms) {
    return new Date(Number(ms)).toLocaleTimeString();
  }

  function renderDecisions(decisions) {
    var body = document.getElementById("decisions");
    body.textContent = "";
    var recent = (decisions || []).slice(-20).reverse();
    recent.forEach(function (d) {
      var tr = document.createElement("tr");
      tr.appendChild(cell(formatTime(d.ts_ms)));
      tr.appendChild(cell(d.request_id));
      tr.appendChild(cell(d.key || "-"));
      tr.appendChild(cell(d.alias));
      tr.appendChild(cell(d.request_type));
      tr.appendChild(cell(d.backend || "-"));
      var status = String(d.status);
      if (d.partial) status += " partial";
      if (d.rate_limited) status += " rate limited";
      tr.appendChild(cell(status, d.status >= 400 || d.partial ? "bad" : ""));
      tr.appendChild(cell(String(d.latency_ms)));
      tr.appendChild(cell(String(d.wait_ms || 0)));
      tr.appendChild(cell(String(d.retries || 0)));
      tr.appendChild(cell(d.prompt_tokens + " + " + d.completion_tokens));
      tr.appendChild(cell(Number(d.cost_usd).toFixed(6)));
      var reason = formatReason(d);
      var td = cell(reason, "reason");
      td.title = reason;
      tr.appendChild(td);
      body.appendChild(tr);
    });
  }

  function renderRoutes(routes) {
    var body = document.getElementById("routes");
    body.textContent = "";
    routes.forEach(function (route) {
      var tr = document.createElement("tr");
      tr.appendChild(cell(route.alias));
      tr.appendChild(cell(route.request_type));
      tr.appendChild(cell(route.max_cost_per_1k_tokens.toFixed(2)));
      tr.appendChild(cell(route.latency_target_ms + " ms"));
      var weights = Object.keys(route.weights || {})
        .map(function (name) { return name + "=" + route.weights[name]; })
        .join(", ");
      tr.appendChild(cell(weights || "backend weights"));
      body.appendChild(tr);
    });
  }

  function load() {
    fetch("/admin/api/status", {
      credentials: "same-origin"
    })
      .then(function (res) {
        if (res.status === 401) {
          throw new Error("Login required. Enter user and password.");
        }
        if (res.status === 503) {
          return res.text().then(function (text) {
            throw new Error(text || "Admin is disabled.");
          });
        }
        if (!res.ok) throw new Error("Status request failed: " + res.status);
        return res.json();
      })
      .then(function (data) {
        loginSection.hidden = true;
        panel.hidden = false;
        loginError.textContent = "";
        statusLine.textContent = data.gateway + " up " + data.uptime_s + " s, config generation " + data.config_generation;
        var usage = data.usage || {};
        var since = usage.since_start || { requests: 0, tokens_in: 0, tokens_out: 0, cost_usd: 0 };
        document.getElementById("uptime").textContent =
          "Since start: " + since.requests + " requests, " +
          since.tokens_in + " tokens in, " + since.tokens_out + " tokens out, " +
          money(since.cost_usd) + " total cost.";
        renderQueue(data.queue);
        renderBackends(data.backends || [], data.stats);
        renderTraffic(data.stats, data.backends || []);
        renderUsageTable("usage-keys", usage.by_key, "key");
        renderUsageTable("usage-backends", usage.by_backend, "backend");
        renderDays(usage.days);
        renderLimits(data.limits);
        renderDecisions(data.decisions);
        renderRoutes(data.routes);
      })
      .catch(function (err) {
        showLogin(err.message);
      });
  }

  loginForm.addEventListener("submit", function (event) {
    event.preventDefault();
    var user = document.getElementById("user").value;
    var password = document.getElementById("password").value;
    fetch("/admin/api/login", {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ user: user, password: password })
    })
      .then(function (res) {
        if (res.ok) {
          load();
          return;
        }
        if (res.status === 429) {
          throw new Error("Too many login tries. Wait one minute and try again.");
        }
        if (res.status === 503) {
          return res.text().then(function (text) {
            throw new Error(text || "Admin is disabled.");
          });
        }
        throw new Error("Login failed. Check user and password.");
      })
      .catch(function (err) {
        showLogin(err.message);
      });
  });

  logoutButton.addEventListener("click", function () {
    fetch("/admin/api/logout", { method: "POST", credentials: "same-origin" })
      .then(function () { showLogin(""); })
      .catch(function (err) { showLogin(err.message); });
  });

  refreshButton.addEventListener("click", load);
  load();
})();
