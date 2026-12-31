(function () {
  "use strict";

  var loginSection = document.getElementById("login");
  var panel = document.getElementById("panel");
  var loginForm = document.getElementById("login-form");
  var loginError = document.getElementById("login-error");
  var statusLine = document.getElementById("status");
  var refreshButton = document.getElementById("refresh");

  var STORAGE_KEY = "router-admin-auth";

  function cell(text, className) {
    var td = document.createElement("td");
    td.textContent = text;
    if (className) td.className = className;
    return td;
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

  function renderBackends(backends) {
    var body = document.getElementById("backends");
    body.textContent = "";
    backends.forEach(function (b) {
      var tr = document.createElement("tr");
      tr.appendChild(cell(b.name));
      tr.appendChild(cell(b.state, b.state === "open" ? "bad" : ""));
      tr.appendChild(cell(b.failures + " of " + b.max_failures));
      tr.appendChild(cell(String(b.health_failures)));
      tr.appendChild(cell(formatHealth(b)));
      tr.appendChild(cell(b.rolling_latency_ms + " ms (last " + b.latency_samples + ")"));
      tr.appendChild(cell(String(b.breaker_opens)));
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

  function formatTried(d) {
    var parts = [];
    (d.skipped || []).forEach(function (s) {
      parts.push("skip " + s.backend + ": " + s.reason);
    });
    (d.attempts || []).forEach(function (a) {
      var label = a.outcome === "success" ? "ok" : a.outcome;
      parts.push(a.backend + " " + label + " (" + a.latency_ms + " ms): " + a.reason);
    });
    return parts.join(" | ");
  }

  function renderDecisions(decisions) {
    var body = document.getElementById("decisions");
    body.textContent = "";
    var recent = decisions.slice(-50).reverse();
    recent.forEach(function (d) {
      var tr = document.createElement("tr");
      tr.appendChild(cell(d.request_id));
      tr.appendChild(cell(d.alias));
      tr.appendChild(cell(d.request_type));
      tr.appendChild(cell(d.backend || "-"));
      var status = String(d.status);
      if (d.partial) status += " partial";
      tr.appendChild(cell(status, d.status >= 400 || d.partial ? "bad" : ""));
      tr.appendChild(cell(String(d.latency_ms)));
      tr.appendChild(cell(String(d.wait_ms || 0)));
      tr.appendChild(cell(String(d.retries || 0)));
      tr.appendChild(cell(d.prompt_tokens + " + " + d.completion_tokens));
      tr.appendChild(cell(Number(d.cost_usd).toFixed(6)));
      tr.appendChild(cell(formatTried(d), "reason"));
      body.appendChild(tr);
    });
  }

  function load() {
    var auth = sessionStorage.getItem(STORAGE_KEY);
    if (!auth) {
      loginSection.hidden = false;
      panel.hidden = true;
      return;
    }
    fetch("/admin/api/status", {
      headers: { "Authorization": "Basic " + auth }
    })
      .then(function (res) {
        if (res.status === 401) {
          sessionStorage.removeItem(STORAGE_KEY);
          throw new Error("Login failed. Check user and password.");
        }
        if (!res.ok) throw new Error("Status request failed: " + res.status);
        return res.json();
      })
      .then(function (data) {
        loginSection.hidden = true;
        panel.hidden = false;
        loginError.textContent = "";
        statusLine.textContent = data.gateway + " up " + data.uptime_s + " s";
        document.getElementById("queue").textContent =
          "Running now: " + data.queue.active + " of " + data.queue.max_concurrent +
          ". Waiting in queue: " + data.queue.waiting + " of " + data.queue.queue_size + ".";
        renderBackends(data.backends || []);
        renderRoutes(data.routes);
        renderDecisions(data.decisions);
      })
      .catch(function (err) {
        loginSection.hidden = false;
        panel.hidden = true;
        loginError.textContent = err.message;
      });
  }

  loginForm.addEventListener("submit", function (event) {
    event.preventDefault();
    var user = document.getElementById("user").value;
    var password = document.getElementById("password").value;
    var encoded = btoa(user + ":" + password);
    sessionStorage.setItem(STORAGE_KEY, encoded);
    load();
  });

  refreshButton.addEventListener("click", load);
  load();
})();
