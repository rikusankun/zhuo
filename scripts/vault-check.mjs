#!/usr/bin/env node
// 检查 vault 双链健康度：孤立页、无效链接、入度分布、类目覆盖。
// 用法：npm run vault:check  [-- --dir <vault路径>] [--json]
import { readdir, readFile } from 'node:fs/promises';
import path from 'node:path';

const argv = process.argv.slice(2);
const getArg = (name, fallback) => {
  const i = argv.indexOf(name);
  return i !== -1 && argv[i + 1] ? argv[i + 1] : fallback;
};

const vaultRoot = path.resolve(getArg('--dir', path.join(process.cwd(), 'data', 'vault')));
const asJson = argv.includes('--json');
const LINK = /\[\[([^\]|#]+)(?:#[^\]|]+)?(?:\|[^\]]+)?\]\]/g;

async function walk(dir) {
  const out = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...(await walk(full)));
    else if (entry.name.endsWith('.md')) out.push(full);
  }
  return out;
}

const books = await readdir(vaultRoot, { withFileTypes: true }).catch(() => []);
const report = { vault: vaultRoot, books: [] };

for (const book of books.filter(b => b.isDirectory() && !/^[._]/.test(b.name))) {
  const dir = path.join(vaultRoot, book.name);
  const files = await walk(dir);
  const notes = new Map(); // 名字 -> 相对路径
  for (const f of files) notes.set(path.basename(f, '.md'), path.relative(dir, f));

  const outgoing = new Map();
  const incoming = new Map();
  const unresolved = new Map();

  for (const f of files) {
    const name = path.basename(f, '.md');
    const text = await readFile(f, 'utf8');
    const targets = new Set();
    for (const m of text.matchAll(LINK)) {
      const t = m[1].trim();
      if (!t || t === name) continue;
      targets.add(t);
      if (!notes.has(t)) {
        if (!unresolved.has(t)) unresolved.set(t, new Set());
        unresolved.get(t).add(path.relative(dir, f));
      }
    }
    outgoing.set(name, targets);
    for (const t of targets) {
      if (!incoming.has(t)) incoming.set(t, new Set());
      incoming.get(t).add(name);
    }
  }

  const orphans = [...notes.keys()].filter(n => outgoing.get(n).size === 0 && !incoming.get(n)?.size);
  const noIncoming = [...notes.keys()].filter(n => !incoming.get(n)?.size);
  const top = [...notes.keys()]
    .map(n => [n, incoming.get(n)?.size ?? 0])
    .sort((a, b) => b[1] - a[1])
    .slice(0, 8);

  report.books.push({
    book: book.name,
    notes: notes.size,
    links: [...outgoing.values()].reduce((s, v) => s + v.size, 0),
    unresolved: Object.fromEntries([...unresolved].map(([k, v]) => [k, [...v]])),
    orphans,
    noIncoming,
    topIncoming: top,
  });
}

if (asJson) {
  console.log(JSON.stringify(report, null, 2));
} else {
  for (const b of report.books) {
    console.log(`\n《${b.book}》 ${b.notes} 个页面，${b.links} 条双链`);
    console.log(`  入度 Top：${b.topIncoming.map(([n, c]) => `${n} ${c}`).join('、') || '—'}`);
    console.log(`  孤立页：${b.orphans.length ? b.orphans.join('、') : '无'}`);
    console.log(`  无入链：${b.noIncoming.length ? b.noIncoming.join('、') : '无'}`);
    const bad = Object.keys(b.unresolved);
    console.log(`  无效链接：${bad.length ? bad.join('、') : '无'}`);
  }
}

const broken = report.books.some(b => Object.keys(b.unresolved).length > 0);
process.exit(broken ? 1 : 0);
