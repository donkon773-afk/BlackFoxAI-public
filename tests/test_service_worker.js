const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const events = {};
const context = {URL, self: {location: {origin: 'https://test.invalid'}, addEventListener: (name, fn) => events[name] = fn},
  fetch: async () => ({ok: false}), caches: {match: async () => undefined}};
vm.runInNewContext(fs.readFileSync(path.join(__dirname, '../web/sw.js'), 'utf8'), context);
for (const resource of ['/install-agent.ps1', '/install-agent.sh', '/updates/latest.json', '/updates/app.exe', '/api/state', '/lab/api/tasks', '/e/ABCD-EFGH', '/join/XYZ']) {
  let cached = false;
  events.fetch({request: {method: 'GET', url: 'https://test.invalid' + resource}, respondWith: () => cached = true});
  assert.equal(cached, false, 'Sensitive or dynamic resource intercepted: ' + resource);
}
for (const resource of ['/', '/app.js', '/style.css']) {
  let cached = false;
  events.fetch({request: {method: 'GET', url: 'https://test.invalid' + resource}, respondWith: () => cached = true});
  assert.equal(cached, true, 'Static shell should remain available offline: ' + resource);
}
console.log('Service worker caches only the static application shell.');
