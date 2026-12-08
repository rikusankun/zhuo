// 人设存储的回归测试（Fix 3：读写不同 key 导致「改了永不生效」）。
//
// 跑法：npm test（node --test tests/）。Node 26 自带 TypeScript 类型擦除，
// 不需要装 vitest/jest，也不用引 @types/node。
//
// 这里用假的 localStorage 驱动 `lib/personaStore`：真正要守住的是
// 「只有一个人设来源」和「旧 key 能被迁移一次」，这两件事都能脱离浏览器验证。

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';

import {
  LEGACY_ACTIVE_KEY,
  LEGACY_SINGLE_KEY,
  PERSONAS_KEY,
  activePersona,
  readPersonaState,
  writePersonaState,
  type PersonaState,
  type StorageLike,
} from '../src/lib/personaStore.ts';

/** 内存版的 localStorage */
function fakeStorage(initial: Record<string, string> = {}): StorageLike & { dump(): Record<string, string> } {
  const map = new Map(Object.entries(initial));
  return {
    getItem: k => (map.has(k) ? (map.get(k) as string) : null),
    setItem: (k, v) => { map.set(k, v); },
    removeItem: k => { map.delete(k); },
    dump: () => Object.fromEntries(map),
  };
}

test('规范格式原样读回，当前项指向正确', () => {
  const store = fakeStorage({
    [PERSONAS_KEY]: JSON.stringify({
      activeId: 'p-2',
      personas: [
        { id: 'p-1', name: '甲', description: 'a' },
        { id: 'p-2', name: '乙', description: 'b' },
      ],
    }),
  });

  const state = readPersonaState(store);

  assert.equal(state.activeId, 'p-2');
  assert.equal(state.personas.length, 2);
  assert.equal(activePersona(state).name, '乙');
});

test('旧数组格式迁移成规范格式，并清掉旧的当前项指针', () => {
  const store = fakeStorage({
    [PERSONAS_KEY]: JSON.stringify([
      { id: 'p-1', name: '甲', description: 'a' },
      { id: 'p-2', name: '乙', description: 'b' },
    ]),
    [LEGACY_ACTIVE_KEY]: 'p-2',
  });

  const state = readPersonaState(store);

  assert.equal(state.activeId, 'p-2', '当前项指针要从旧 key 搬过来');
  assert.equal(state.personas.length, 2);
  // 迁移后只写规范 key，旧 key 不再留着
  const dump = store.dump();
  assert.equal(dump[LEGACY_ACTIVE_KEY], undefined, '旧的当前项指针应被清掉');
  const written = JSON.parse(dump[PERSONAS_KEY]);
  assert.equal(written.activeId, 'p-2');
  assert.equal(written.personas.length, 2);
});

test('旧单个人设 key 迁移成列表里的一项，并清掉旧 key', () => {
  const store = fakeStorage({
    [LEGACY_SINGLE_KEY]: JSON.stringify({ name: '苏菲', description: '喜欢糖葫芦' }),
  });

  const state = readPersonaState(store);

  assert.equal(state.personas.length, 1);
  assert.equal(activePersona(state).name, '苏菲');
  assert.equal(activePersona(state).description, '喜欢糖葫芦');
  const dump = store.dump();
  assert.equal(dump[LEGACY_SINGLE_KEY], undefined, '旧单个人设 key 应被清掉');
  assert.ok(dump[PERSONAS_KEY], '迁移结果要写进规范 key');
});

test('迁移跑一次和跑一百次结果一样（幂等）', () => {
  const store = fakeStorage({
    [LEGACY_SINGLE_KEY]: JSON.stringify({ name: '苏菲', description: 'x' }),
  });

  const first = readPersonaState(store);
  const second = readPersonaState(store);
  const third = readPersonaState(store);

  assert.deepEqual(first, second);
  assert.deepEqual(second, third);
});

test('什么都没存过时给默认人设，不炸', () => {
  const store = fakeStorage();
  const state = readPersonaState(store);
  assert.equal(state.personas.length, 1);
  assert.equal(activePersona(state).name, '用户');
});

test('存储损坏时回默认，不抛异常', () => {
  const store = fakeStorage({ [PERSONAS_KEY]: '{不是 JSON' });
  const state = readPersonaState(store);
  assert.equal(state.personas.length, 1);
});

test('当前项指针失效（人设被删）时落到列表第一项', () => {
  const state: PersonaState = {
    activeId: 'p-missing',
    personas: [{ id: 'p-1', name: '甲', description: '' }],
  };
  assert.equal(activePersona(state).id, 'p-1');
});

test('writePersonaState 只写规范 key，不会又造出第二份人设', () => {
  const store = fakeStorage();
  writePersonaState(
    { activeId: 'p-1', personas: [{ id: 'p-1', name: '甲', description: '' }] },
    store,
  );
  const dump = store.dump();
  assert.deepEqual(Object.keys(dump), [PERSONAS_KEY]);
});

test('源码里只有 personaStore 碰过旧的单个人设 key', () => {
  // 防回归：以前 App 写 zhuo.persona、面板读 zhuo.personas，两套 key 各写各的。
  // 现在人设的读写必须收敛到 lib/personaStore 一处。
  // 注释里提到这个 key 是允许的（说明历史），所以先把注释去掉再查。
  const srcDir = path.resolve(import.meta.dirname, '../src');
  const files: string[] = [];
  const walk = (dir: string) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (/\.tsx?$/.test(entry.name)) files.push(full);
    }
  };
  walk(srcDir);

  const offenders: string[] = [];
  for (const file of files) {
    const rel = path.relative(srcDir, file).replace(/\\/g, '/');
    if (rel === 'lib/personaStore.ts') continue;
    const text = readFileSync(file, 'utf8')
      .replace(/\/\*[\s\S]*?\*\//g, '')
      .replace(/(^|[^:])\/\/.*$/gm, '$1');
    if (text.includes('zhuo.persona')) offenders.push(rel);
  }
  assert.deepEqual(offenders, [], `这些文件还在直接碰旧的单个人设 key：${offenders.join(', ')}`);
});
