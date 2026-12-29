// vite build 之后把可压缩的静态产物压成同名 .gz，服务端按 Accept-Encoding 直接派发。
// 只用 Node 内置 zlib，零新依赖。
import { promises as fs } from "node:fs";
import { gzipSync } from "node:zlib";
import { join, extname } from "node:path";

const EXTS = new Set([".js", ".css", ".svg", ".json", ".map", ".html"]);

async function* walk(dir) {
  for (const entry of await fs.readdir(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) yield* walk(full);
    else yield full;
  }
}

let count = 0;
for await (const file of walk("dist")) {
  if (!EXTS.has(extname(file)) || file.endsWith(".gz")) continue;
  const data = await fs.readFile(file);
  await fs.writeFile(`${file}.gz`, gzipSync(data, { level: 9 }));
  count += 1;
}
console.log(`[gzip] ${count} 个文件已预压缩（.gz）`);
