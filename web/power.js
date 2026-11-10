/* Cluster power: estimates of devices, never a sum of duplicate node scopes. */
"use strict";
const ClusterPower = {
  number(v) { return typeof v === "number" && Number.isFinite(v) && v >= 0; },
  fresh(d, now) {
    const ts = d.sensors?.ts;
    return d.online !== false && this.number(ts) && now - ts >= -5 && now - ts <= 30 &&
      this.number(d.sensors?.power?.total_w_est);
  },
  sourceKey(d, n) {
    if (d.source === "local") return "local";
    const address = d.net?.agent_url || n.agent_url || n.telemetry?.url;
    if (address) {
      try { return "agent:" + new URL(address).href.replace(/\/$/, ""); }
      catch (_) { return "agent:" + String(address).replace(/\/$/, ""); }
    }
    return d.hostname ? "host:" + d.hostname : "node:" + n.key;
  },
  device(candidates) {
    candidates.sort((a, b) => b.sensors.ts - a.sensors.ts);
    // An unfiltered source already contains all of that device's GPUs.
    const full = candidates.find(d => !d.sensors.power.shared_host);
    const best = full || candidates[0], s = best.sensors, p = s.power;
    let total, gpu = 0, gpuKnown = false, partial = false;
    const ane = this.number(p.ane_w) ? p.ane_w : 0;
    if (full) {
      total = p.total_w_est + ane;
      if (this.number(p.gpu_w)) { gpu = p.gpu_w; gpuKnown = true; }
      else {
        const gpus = s.gpus || [];
        gpuKnown = gpus.some(g => this.number(g.power_w));
        gpu = gpus.reduce((sum, g) => sum + (this.number(g.power_w) ? g.power_w : 0), 0);
      }
      partial = !gpuKnown || (s.gpus || []).some(g => !this.number(g.power_w)) ||
        ![p.cpu_w, p.ram_w_est, p.platform_w_est].every(v => this.number(v));
    } else {
      if (![p.cpu_w, p.ram_w_est, p.platform_w_est].every(v => this.number(v))) return null;
      const unique = new Map();
      for (const d of candidates) for (const g of d.sensors.gpus || []) {
        const id = g.uuid || (g.index != null ? "index:" + g.index : "name:" + g.name);
        if (!unique.has(id)) unique.set(id, g);
      }
      for (const g of unique.values()) {
        if (this.number(g.power_w)) { gpu += g.power_w; gpuKnown = true; }
        else partial = true;
      }
      if (!unique.size) {
        // Without GPU identity, adding scoped aggregates could count a GPU twice.
        gpu = Math.max(...candidates.map(d => this.number(d.sensors.power.gpu_w) ? d.sensors.power.gpu_w : 0));
        partial = true;
      }
      total = p.cpu_w + p.ram_w_est + p.platform_w_est + gpu + ane;
    }
    const measured = this.number(p.soc_w) ? p.soc_w :
      (p.cpu_measured && this.number(p.cpu_w) ? p.cpu_w : 0) + (gpuKnown ? gpu : 0) + ane;
    const measuredKnown = this.number(p.soc_w) ||
      (p.cpu_measured && this.number(p.cpu_w)) || gpuKnown || this.number(p.ane_w);
    if (!this.number(total) || measured > total + 0.1) return null;
    return {total, measured, measuredKnown, partial};
  },
  aggregate(T, nodes, now = Date.now() / 1000) {
    const groups = new Map();
    for (const [key, n] of Object.entries(nodes)) {
      const d = T.nodes?.[key] || {};
      const id = this.sourceKey(d, {...n, key});
      if (!groups.has(id)) groups.set(id, {names: [], candidates: []});
      const group = groups.get(id); group.names.push(n.name || key);
      if (this.fresh(d, now)) group.candidates.push(d);
      if (id === "local" && this.fresh({...T.host, online: true}, now) &&
          !group.candidates.includes(T.host)) group.candidates.push(T.host);
    }
    let total = 0, measured = 0, included = 0, measuredDevices = 0;
    const missing = [], partial = [];
    for (const group of groups.values()) {
      const value = group.candidates.length ? this.device(group.candidates) : null;
      if (!value) { missing.push(group.names.join(" / ")); continue; }
      total += value.total; measured += value.measured; included++;
      if (value.measuredKnown) measuredDevices++;
      if (value.partial) partial.push(group.names.join(" / "));
    }
    return {total: included ? total : null, measured, measuredDevices, included, devices: groups.size, missing, partial};
  },
  render(T, nodes) {
    const r = this.aggregate(T, nodes);
    const incomplete = r.missing.length || r.partial.length;
    $("clusterPower").innerHTML =
      Telemetry.stat("Общая мощность", r.total == null ? "нет данных" : `≈ ${r.total.toFixed(1)} Вт`, incomplete ? "оценка · неполные данные" : "оценка потребления устройств", null) +
      Telemetry.stat("Измеренные компоненты", r.measuredDevices ? `${r.measured.toFixed(1)} Вт` : "нет данных", "CPU / GPU / ANE — уже входят в сумму", null) +
      Telemetry.stat("Учтено устройств", `${r.included} / ${r.devices}`, `${Object.keys(nodes).length} логических узлов · общие источники учтены один раз`, null) +
      `<div class="tel-hint small">Это оценка мощности оборудования, а не измерение из розетки: ОЗУ и плата оценены; потери блока питания, зарядка батарей и мониторы не учитываются.${r.missing.length ? `<br>Нет свежих данных: ${r.missing.map(esc).join(", ")}.` : ""}${r.partial.length ? `<br>Неполные компоненты: ${r.partial.map(esc).join(", ")}.` : ""}</div>`;
  },
};
