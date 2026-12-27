// What a theme's frame CSS may say (dist/theme.js, check), and that the shipped themes still pass.
//   node crates/arcade-desktop/tests/theme_rules.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "..", "dist", "theme.js"), "utf8");
const document = { querySelectorAll: () => [], addEventListener: () => {}, getElementById: () => null };
const THEME = vm.runInNewContext(src + "\n;THEME", { document, window: {}, console, localStorage: { getItem: () => null }, setTimeout, DOMParser: undefined });
const dir = path.join(__dirname, "..", "..", "..", "docs", "themes");
const manifest = (f) => JSON.parse(/<script type="application\/arcade-theme\+json">([\s\S]*?)<\/script>/.exec(fs.readFileSync(path.join(dir, f), "utf8"))[1]);
const files = fs.readdirSync(dir).filter((f) => f.endsWith(".html"));
for (const f of files) assert.doesNotThrow(() => THEME.check(manifest(f)), f);
const base = manifest(files[0]);
const ok = (css) => { try { THEME.check({ ...base, chrome: css }); return true; } catch { return false; } };
for (const css of [".clock{padding:2px 8px}", ".clock{padding:2em}", ".bar{box-shadow:0 0 8px rgba(0,0,0,.4)}", ".task{outline:1px dotted #000;outline-offset:-4px}",
  ".topbar{background:linear-gradient(#fff,#000)}", ".bar{backdrop-filter:blur(8px)}", ".clock{font-size:12.5px}"]) assert(ok(css), css);
for (const css of [".clock{padding:calc(64px + 64px)}", ".clock{padding:max(1px,2px)}", ".bar{box-shadow:0 clamp(1px,2px,3px) #000}", ".bar{margin:var(--x)}", ".bar{padding:env(x)}",
  ".clock{font-size:1.5em}", ".clock{font-size:xxx-large}", ".clock{font-size:larger}", ".clock{padding:4em}", ".win{outline:9px solid #000;outline-offset:-9px}",
  ".clock{padding:CALC(64px + 64px)}", ".bar{background:image(#000)}"]) assert(!ok(css), css);
// Quotes, brackets and comments the checker and a browser could read differently are refused; a font's quoted name isn't.
for (const css of ['.bar{font-family:"Segoe UI",\'Noto Sans\',sans-serif}', '.bar{background:url("data:image/png;base64,AAAA") #fff}', ".bar{background:linear-gradient(rgba(0,0,0,.5),\n#fff)}"]) assert(ok(css), css);
for (const css of ['.clock{color:"red}', '.clock{font-family:"a\n;b"}', ".clock{font-family:'a}", '.clock{color:"red"}', '.clock{background:url("data:image/png;base64,AAAA)}', ".clock{background:url(data:image/png;base64,AAAA')}",
  ".clock{color:rgb(0,0,0}", ".clock{color:red)}", ".clock{color:[red}", ".clock{color:red //**/*}", ".clock{padding:1px */ 2px}"]) assert(!ok(css), css);
console.log(`ok: ${files.length} shipped themes`);
