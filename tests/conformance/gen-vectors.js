// Generates golden vectors from Postman's own libraries: node gen-vectors.js
const fs = require('fs'), path = require('path'), sdk = require('postman-collection'),
  enc = require('postman-url-encoder');
const urls = ['http://localhost:3000/get','localhost:3000/get?a=b','example.com','HTTPS://EXAMPLE.com/A/b',
 'http://h/a b/c?x=1 2&y=ü','http://h/a%20b?x=%20&y=%zz','http://h/?','http://h?','http://h/p?a','http://h/p?a=&b&=c&&d=1',
 'http://u:p@h/x','http://us er:p:w@h/x','http://h/{{v}}/x?q={{w}}','{{base}}/users?page=1','{{base_{{env}}}}/x',
 'http://h/a//b/../c/./d','http://h/x?q=a#frag ment','http://h/x?q="<>\'','http://[::1]:8080/x','http:///h/x',
 'http:\\\\h\\p','http://h/p?next=http://o/x?y=z','http://h/a;b=c,d/e@f:g!$&\'()*+','http://h/`^|[]','http://h/p?`^|[]{}\\',
 'http://বাংলা.com/বাংলা?ক=খ','http://h/x?a=b+c%2B','  http://h/lead','http://h/{{a.b/c?d}}/y','http://h:{{port}}/x',
 'http://h/x?tag=a&tag=b&tag=','ws://h/s','http://h/x?a=1;b=2','http://H.Com:80/','','http://h/x?#','http://h/🎉?e=🎉'];
const objs = [
 { host:['h'], path:['users',':id','x'], variable:[{key:'id',value:'4 2'}] },
 { protocol:'https', host:'api.h.com', path:'/a/b', port:'8443', query:[{key:'a',value:'1'},{key:'b',value:'2',disabled:true},{key:'c',value:null}] },
 { raw:'ignored', protocol:'http', host:['h'], path:['v',':file.json'], variable:[{id:'file',value:'data'}] },
 { host:['h'], path:['x'], query:[{key:'a',value:'1',disabled:true}] },
 { host:['h'], path:['x'], query:[{key:'a&b',value:'c&d=e#f'}] },
 { host:['h'], path:['x'], query:{a:'1',b:'2'} },
 { host:['h'], path:['x',':empty',':none'], variable:[{key:'empty',value:''}] },
 { host:['h'], path:[''], query:[], hash:'t' }];
const out = [...urls, ...objs].map(i => { const u = new sdk.Url(i); const n = enc.toNodeUrl(u), r = enc.toNodeUrl(u, true);
  return { input: i, string: u.toString(), href: n.href, path: n.path, host: n.host, unencodedPath: r.path }; });
const bases = 'http://u:p@h:81/a/b/c?q=1#z';
const rel = ['', '/x','x','../x','?y=2','#f','//o/p','https://o/p','x?u=http://z','/a b'];
const vars = [{ key:'env',value:'dev'},{key:'base_dev',value:'http://d'},{key:'loop',value:'{{loop}}'},{key:'a',value:'{{b}}'},{key:'b',value:'{{a}}'},
 {key:'n',value:'x{{env}}'},{key:'num',value:7},{key:'t',value:true},{key:'nul',value:null},{key:'e',value:''},{key:'off',value:'1',disabled:true},{key:' sp ',value:'S'},{key:'obj',value:{q:1}}];
const strs = ['{{env}}','{{base_{{env}}}}/x','{{loop}}','{{a}}','{{n}}{{n}}','{{num}}-{{t}}','{{nul}}','[{{e}}]','{{off}}','{{ sp }}','{{sp}}','{{missing}} {{env}}','{{}}','{{{env}}}','{ {env} }','{{obj}}'];
const list = new sdk.VariableList(null, vars);
fs.writeFileSync(path.join(__dirname, '../golden/postman-vectors.json'), JSON.stringify({
  urls: out, resolve: rel.map(r => ({ base: bases, relative: r, result: enc.resolveNodeUrl(bases, r) })),
  variables: vars, substitutions: strs.map(s => ({ input: s, output: sdk.Property.replaceSubstitutions(s, [list]) }))
}, null, 1));
