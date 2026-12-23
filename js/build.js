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
// Sucrase (MIT) turns ES modules into CommonJS for `pm.require`. Its files become one script that
// evaluates to its `transform` function. Source maps and the check of options are not needed.
const files = {}, unused = { '@jridgewell/gen-mapping': 1, 'ts-interface-checker': 1 };
const add = (file) => {
  if (files[file]) return file;
  files[file] = ' ';
  files[file] = fs.readFileSync(path.join(modules, file), 'utf8').replace(/require\((['"])(.+?)\1\)/g, (all, q, name) => {
    if (unused[name]) return '({})';
    const from = path.join(modules, name.startsWith('.') ? path.join(path.dirname(file), name) : name);
    let found;
    // Comments mention modules too.
    try { found = require.resolve(from); } catch { return all; }
    return `require(${JSON.stringify(add(path.relative(modules, found).split(path.sep).join('/')))})`;
  });
  return file;
};
// `index.js` also loads the command line parts, so this starts lower.
fs.writeFileSync(path.join(out, 'sucrase.js'), (() => {
  const roots = ['parser/index', 'TokenProcessor', 'CJSImportProcessor', 'HelperManager', 'NameManager', 'identifyShadowedGlobals', 'transformers/RootTransformer', 'util/getTSImportedNames'];
  roots.forEach((r) => add(`sucrase/dist/${r}.js`));
  const defs = Object.entries(files).map(([f, code]) => `${JSON.stringify(f)}:function(module,exports,require){${code}\n}`).join(',\n');
  const get = (r) => `load("sucrase/dist/${r}.js").default`;
  return `(function(){var defs={${defs}},cache={};function load(f){if(cache[f])return cache[f].exports;var m=cache[f]={exports:{}};defs[f](m,m.exports,load);return m.exports}
return function(code){
  var options={transforms:["imports"],disableESTransforms:true};
  var file=load("sucrase/dist/parser/index.js").parse(code,false,false,false);
  var names=new (${get('NameManager')})(code,file.tokens),helpers=new (load("sucrase/dist/HelperManager.js").HelperManager)(names);
  var tokens=new (load("sucrase/dist/TokenProcessor.js").default)(code,file.tokens,false,true,helpers);
  var imports=new (${get('CJSImportProcessor')})(names,tokens,false,options,false,false,helpers);
  imports.preprocessTokens();
  load("sucrase/dist/identifyShadowedGlobals.js").default(tokens,file.scopes,imports.getGlobalNames());
  return new (${get('transformers/RootTransformer')})({tokenProcessor:tokens,scopes:file.scopes,nameManager:names,importProcessor:imports,helperManager:helpers},["imports"],false,options).transform().code;
}})()\n`;
})());
fs.copyFileSync(path.join(modules, 'sucrase/LICENSE'), path.join(out, 'SUCRASE-LICENSE'));
