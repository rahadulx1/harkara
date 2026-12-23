// Extracts Postman's sandbox (Apache-2.0) from npm into js/vendor: node js/build.js
// Run `npm install` in tests/conformance first. The versions are pinned there.
const fs = require('fs'), path = require('path'), zlib = require('zlib');
const modules = path.join(__dirname, '../tests/conformance/node_modules');
const out = path.join(__dirname, 'vendor');
fs.mkdirSync(out, { recursive: true });
require(path.join(modules, 'postman-sandbox/.cache/bootcode.browser.js'))((err, code) => {
  if (err) throw err;
  fs.writeFileSync(path.join(out, 'sandbox.js'), code);
  console.log('sandbox.js', code.length);
});
fs.writeFileSync(path.join(out, 'bridge.js'), require(path.join(modules, 'uvm/lib/bridge-client.js'))());
fs.copyFileSync(path.join(modules, 'postman-sandbox/LICENSE.md'), path.join(out, 'LICENSE.md'));
// Handlebars (MIT) comes with Newman. Templates of `pm.visualizer` use it.
const handlebars = path.join(modules, 'handlebars');
fs.copyFileSync(path.join(handlebars, 'dist/handlebars.min.js'), path.join(out, 'handlebars.js'));
fs.copyFileSync(path.join(handlebars, 'LICENSE'), path.join(out, 'HANDLEBARS-LICENSE'));
