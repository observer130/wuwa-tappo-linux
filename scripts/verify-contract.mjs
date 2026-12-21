import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { isDeepStrictEqual } from 'node:util';
import { inventoryAssets } from './inventory-contract.mjs';

export const DEFAULT_ASSET_DIRECTORY = fileURLToPath(new URL('../frontend/assets/', import.meta.url));
export const DEFAULT_SNAPSHOT_PATH = fileURLToPath(new URL('../tests/contracts.json', import.meta.url));

const TOP_LEVEL_SECTIONS = [
  'schemaVersion', 'sourceApplication', 'runtimeConstants', 'bootContract',
  'nativeAliases', 'commands', 'events', 'dynamicCalls',
];
const CATEGORY_ORDER = [
  'version/fingerprint', 'sourceApplication', 'runtimeConstants', 'bootContract',
  'nativeAliases', 'commands', 'events', 'schema', 'evidence', 'dynamicCalls', 'structure',
];

function compareCodeUnits(left, right) {
  return left < right ? -1 : left > right ? 1 : 0;
}

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function sortedUnion(left, right) {
  return [...new Set([...left, ...right])].sort(compareCodeUnits);
}

function formatPath(parts) {
  let result = '';
  for (const part of parts) {
    if (typeof part === 'number') result += `[${part}]`;
    else if (/^[A-Za-z_$][\w$-]*$/.test(part)) result += result ? `.${part}` : part;
    else result += `[${JSON.stringify(part)}]`;
  }
  return result;
}

function displayValue(value) {
  const text = JSON.stringify(value);
  if (text === undefined) return 'undefined';
  return text.length > 160 ? `${text.slice(0, 157)}...` : text;
}

function describeChange(difference) {
  if (difference.kind === 'added') return `${difference.path} 新增 ${displayValue(difference.actual)}`;
  if (difference.kind === 'removed') return `${difference.path} 删除 ${displayValue(difference.expected)}`;
  return `${difference.path}: ${displayValue(difference.expected)} -> ${displayValue(difference.actual)}`;
}

function formatDifference(difference) {
  const marker = difference.kind === 'added' ? '+' : difference.kind === 'removed' ? '-' : '~';
  if (difference.detail !== undefined) return `${marker} ${difference.path}: ${difference.detail}`;
  return `${marker} ${describeChange(difference)}`;
}

function diffValues(expected, actual, pathParts, categoryFor, emit) {
  if (isDeepStrictEqual(expected, actual)) return;
  if (isPlainObject(expected) && isPlainObject(actual)) {
    for (const key of sortedUnion(Object.keys(expected), Object.keys(actual))) {
      const childParts = [...pathParts, key];
      const hasExpected = Object.hasOwn(expected, key);
      const hasActual = Object.hasOwn(actual, key);
      if (!hasExpected) emit(categoryFor(childParts), formatPath(childParts), 'added', undefined, actual[key]);
      else if (!hasActual) emit(categoryFor(childParts), formatPath(childParts), 'removed', expected[key], undefined);
      else diffValues(expected[key], actual[key], childParts, categoryFor, emit);
    }
    return;
  }
  if (Array.isArray(expected) && Array.isArray(actual)) {
    for (let index = 0; index < Math.max(expected.length, actual.length); index++) {
      const childParts = [...pathParts, index];
      if (index >= expected.length) emit(categoryFor(childParts), formatPath(childParts), 'added', undefined, actual[index]);
      else if (index >= actual.length) emit(categoryFor(childParts), formatPath(childParts), 'removed', expected[index], undefined);
      else diffValues(expected[index], actual[index], childParts, categoryFor, emit);
    }
    return;
  }
  emit(categoryFor(pathParts), formatPath(pathParts), 'changed', expected, actual);
}

function collectDifferences(expected, actual, pathParts, categoryFor) {
  const leaves = [];
  const emit = (category, pathLabel, kind, expectedValue, actualValue) => {
    leaves.push({ category, path: pathLabel, kind, expected: expectedValue, actual: actualValue });
  };
  diffValues(expected, actual, pathParts, categoryFor, emit);
  return leaves;
}

function indexEntries(entries) {
  if (!Array.isArray(entries)) return null;
  const index = new Map();
  for (const entry of entries) {
    if (!isPlainObject(entry) || typeof entry.name !== 'string' || index.has(entry.name)) return null;
    index.set(entry.name, entry);
  }
  return index;
}

function indexAliases(entries) {
  if (!Array.isArray(entries)) return null;
  const index = new Map();
  for (const entry of entries) {
    if (!isPlainObject(entry) || typeof entry.file !== 'string' || typeof entry.name !== 'string') return null;
    const key = `${entry.file}\0${entry.name}`;
    if (index.has(key)) return null;
    index.set(key, entry);
  }
  return index;
}

function describeCommand(command) {
  const parts = [];
  if (typeof command.kind === 'string') parts.push(`kind=${command.kind}`);
  if (Array.isArray(command.scopes)) parts.push(`scopes=${command.scopes.join(',')}`);
  return parts.length ? `（${parts.join('，')}）` : '';
}

function describeEvent(event) {
  return Array.isArray(event.operations) ? `（operations=${event.operations.join(',')}）` : '';
}

// Expected is the committed snapshot; actual is regenerated from the official
// assets. Every leaf that differs is reported with a stable path so schema,
// evidence, scope, and fingerprint drift all fail instead of being summarized
// away. Commands and events are keyed by name so additions and removals do not
// shift unrelated entries.
export function compareContracts(expected, actual) {
  const differences = [];
  const add = (category, pathLabel, kind, expectedValue, actualValue) => {
    differences.push({ category, path: pathLabel, kind, expected: expectedValue, actual: actualValue });
  };
  const addDetail = (category, pathLabel, kind, detail) => {
    differences.push({ category, path: pathLabel, kind, detail });
  };
  const emitDeep = (expectedValue, actualValue, pathParts, categoryFor) => {
    diffValues(expectedValue, actualValue, pathParts, categoryFor, add);
  };
  const emitEvidence = (expectedValue, actualValue, pathParts) => {
    const leaves = collectDifferences(expectedValue, actualValue, pathParts, () => 'evidence');
    if (!leaves.length) return;
    addDetail('evidence', formatPath(pathParts), 'changed', `${leaves.length} 处差异，首个 ${describeChange(leaves[0])}`);
  };

  if (!isPlainObject(expected) || !isPlainObject(actual)) {
    emitDeep(expected, actual, ['contract'], () => 'structure');
    return differences;
  }

  function compareEntryFields(expectedEntry, actualEntry, entryPath, categoryForField) {
    for (const field of sortedUnion(Object.keys(expectedEntry), Object.keys(actualEntry))) {
      if (field === 'name') continue;
      const fieldPath = [...entryPath, field];
      const hasExpected = Object.hasOwn(expectedEntry, field);
      const hasActual = Object.hasOwn(actualEntry, field);
      if (field === 'callSites') {
        if (!hasExpected && !hasActual) continue;
        if (!hasExpected) addDetail('evidence', formatPath(fieldPath), 'added', '新增调用证据');
        else if (!hasActual) addDetail('evidence', formatPath(fieldPath), 'removed', '删除调用证据');
        else emitEvidence(expectedEntry.callSites, actualEntry.callSites, fieldPath);
        continue;
      }
      const category = categoryForField(field);
      if (!hasExpected) add(category, formatPath(fieldPath), 'added', undefined, actualEntry[field]);
      else if (!hasActual) add(category, formatPath(fieldPath), 'removed', expectedEntry[field], undefined);
      else emitDeep(expectedEntry[field], actualEntry[field], fieldPath, () => category);
    }
  }

  function compareCommands(expectedEntries, actualEntries) {
    const expectedIndex = indexEntries(expectedEntries);
    const actualIndex = indexEntries(actualEntries);
    if (!expectedIndex || !actualIndex) {
      emitDeep(expectedEntries, actualEntries, ['commands'], () => 'commands');
      return;
    }
    for (const name of sortedUnion(expectedIndex.keys(), actualIndex.keys())) {
      const entryPath = ['commands', name];
      const expectedCommand = expectedIndex.get(name);
      const actualCommand = actualIndex.get(name);
      if (!expectedCommand) {
        addDetail('commands', formatPath(entryPath), 'added', `新增命令${describeCommand(actualCommand)}`);
        continue;
      }
      if (!actualCommand) {
        addDetail('commands', formatPath(entryPath), 'removed', `删除命令${describeCommand(expectedCommand)}`);
        continue;
      }
      compareEntryFields(expectedCommand, actualCommand, entryPath, field => (
        field === 'request' || field === 'response' ? 'schema' : field === 'callSites' ? 'evidence' : 'commands'
      ));
    }
  }

  function compareEvents(expectedEntries, actualEntries) {
    const expectedIndex = indexEntries(expectedEntries);
    const actualIndex = indexEntries(actualEntries);
    if (!expectedIndex || !actualIndex) {
      emitDeep(expectedEntries, actualEntries, ['events'], () => 'events');
      return;
    }
    for (const name of sortedUnion(expectedIndex.keys(), actualIndex.keys())) {
      const entryPath = ['events', name];
      const expectedEvent = expectedIndex.get(name);
      const actualEvent = actualIndex.get(name);
      if (!expectedEvent) {
        addDetail('events', formatPath(entryPath), 'added', `新增事件${describeEvent(actualEvent)}`);
        continue;
      }
      if (!actualEvent) {
        addDetail('events', formatPath(entryPath), 'removed', `删除事件${describeEvent(expectedEvent)}`);
        continue;
      }
      compareEntryFields(expectedEvent, actualEvent, entryPath, field => (
        field === 'payload' ? 'schema' : field === 'callSites' ? 'evidence' : 'events'
      ));
    }
  }

  function compareNativeAliases(expectedEntries, actualEntries) {
    const expectedIndex = indexAliases(expectedEntries);
    const actualIndex = indexAliases(actualEntries);
    if (!expectedIndex || !actualIndex) {
      emitDeep(expectedEntries, actualEntries, ['nativeAliases'], () => 'nativeAliases');
      return;
    }
    for (const key of sortedUnion(expectedIndex.keys(), actualIndex.keys())) {
      const [file, name] = key.split('\0');
      const aliasPath = ['nativeAliases', file, name];
      const expectedAlias = expectedIndex.get(key);
      const actualAlias = actualIndex.get(key);
      if (!expectedAlias) {
        addDetail('nativeAliases', formatPath(aliasPath), 'added', `新增别名 role=${actualAlias.role ?? '?'}`);
        continue;
      }
      if (!actualAlias) {
        addDetail('nativeAliases', formatPath(aliasPath), 'removed', `删除别名 role=${expectedAlias.role ?? '?'}`);
        continue;
      }
      emitDeep(expectedAlias, actualAlias, aliasPath, () => 'nativeAliases');
    }
  }

  const allKeys = sortedUnion(Object.keys(expected), Object.keys(actual));
  for (const key of allKeys) {
    if (!TOP_LEVEL_SECTIONS.includes(key)) continue;
    const hasExpected = Object.hasOwn(expected, key);
    const hasActual = Object.hasOwn(actual, key);
    if (!hasExpected && !hasActual) continue;
    if (!hasExpected) {
      addDetail('structure', formatPath([key]), 'added', `快照缺少顶层字段 ${key}`);
      continue;
    }
    if (!hasActual) {
      addDetail('structure', formatPath([key]), 'removed', `快照多出顶层字段 ${key}`);
      continue;
    }
    if (key === 'schemaVersion') {
      emitDeep(expected[key], actual[key], ['schemaVersion'], () => 'structure');
    } else if (key === 'sourceApplication') {
      if (!isPlainObject(expected[key]) || !isPlainObject(actual[key])) {
        emitDeep(expected[key], actual[key], ['sourceApplication'], () => 'sourceApplication');
        continue;
      }
      for (const field of sortedUnion(Object.keys(expected[key]), Object.keys(actual[key]))) {
        const childParts = ['sourceApplication', field];
        const category = field === 'version' || field === 'assetSha256' ? 'version/fingerprint' : 'sourceApplication';
        if (!Object.hasOwn(expected[key], field)) add(category, formatPath(childParts), 'added', undefined, actual[key][field]);
        else if (!Object.hasOwn(actual[key], field)) add(category, formatPath(childParts), 'removed', expected[key][field], undefined);
        else emitDeep(expected[key][field], actual[key][field], childParts, () => category);
      }
    } else if (key === 'runtimeConstants' || key === 'bootContract') {
      emitDeep(expected[key], actual[key], [key], () => key);
    } else if (key === 'nativeAliases') {
      compareNativeAliases(expected[key], actual[key]);
    } else if (key === 'commands') {
      compareCommands(expected[key], actual[key]);
    } else if (key === 'events') {
      compareEvents(expected[key], actual[key]);
    } else if (key === 'dynamicCalls') {
      emitDeep(expected[key], actual[key], ['dynamicCalls'], () => 'dynamicCalls');
    }
  }
  for (const key of allKeys) {
    if (TOP_LEVEL_SECTIONS.includes(key)) continue;
    const childParts = [key];
    const hasExpected = Object.hasOwn(expected, key);
    const hasActual = Object.hasOwn(actual, key);
    if (!hasExpected) add('structure', formatPath(childParts), 'added', undefined, actual[key]);
    else if (!hasActual) add('structure', formatPath(childParts), 'removed', expected[key], undefined);
    else emitDeep(expected[key], actual[key], childParts, () => 'structure');
  }
  return differences;
}

export function formatContractDifferences(differences) {
  const grouped = new Map();
  for (const difference of differences) {
    if (!grouped.has(difference.category)) grouped.set(difference.category, []);
    grouped.get(difference.category).push(difference);
  }
  const categories = [...grouped.keys()].sort((left, right) => {
    const leftRank = CATEGORY_ORDER.includes(left) ? CATEGORY_ORDER.indexOf(left) : CATEGORY_ORDER.length;
    const rightRank = CATEGORY_ORDER.includes(right) ? CATEGORY_ORDER.indexOf(right) : CATEGORY_ORDER.length;
    return leftRank - rightRank || compareCodeUnits(left, right);
  });
  const lines = [];
  for (const category of categories) {
    lines.push(`[${category}]`);
    for (const difference of grouped.get(category)) lines.push(`  ${formatDifference(difference)}`);
  }
  return lines.join('\n');
}

export function summarizeInventory(inventory) {
  const commands = Array.isArray(inventory?.commands) ? inventory.commands : [];
  const countScoped = scope => commands.filter(item => (
    item?.kind === 'application' && Array.isArray(item.scopes) && item.scopes.includes(scope)
  )).length;
  return {
    version: inventory?.sourceApplication?.version ?? null,
    region: inventory?.sourceApplication?.region ?? null,
    assetSha256: inventory?.sourceApplication?.assetSha256 ?? null,
    runtimeCommands: countScoped('application-runtime'),
    installerCommands: countScoped('windows-installer'),
    pluginCommands: commands.filter(item => item?.kind === 'plugin').length,
    events: Array.isArray(inventory?.events) ? inventory.events.length : 0,
    dynamicCalls: Array.isArray(inventory?.dynamicCalls) ? inventory.dynamicCalls.length : 0,
  };
}

export function describeInventory(inventory) {
  const summary = summarizeInventory(inventory);
  return `版本 ${summary.version}（${summary.region}），运行时应用命令 ${summary.runtimeCommands}，安装器命令 ${summary.installerCommands}，插件命令 ${summary.pluginCommands}，事件 ${summary.events}，资源指纹 ${summary.assetSha256}`;
}

export function formatInventorySummary(inventory) {
  return `契约检查通过：${describeInventory(inventory)}`;
}

function ensureAssetDirectory(assetDirectory) {
  let stat;
  try {
    stat = fs.statSync(assetDirectory);
  } catch (error) {
    if (error.code === 'ENOENT' || error.code === 'ENOTDIR') {
      throw new Error(`未找到官方前端资源目录：${assetDirectory}\n请先按 docs/building.md 获取官方前端资源到 frontend/assets，再运行 npm run contract:check。`);
    }
    throw new Error(`无法读取官方前端资源目录 ${assetDirectory}：${error.message}`);
  }
  if (!stat.isDirectory()) throw new Error(`官方前端资源路径不是目录：${assetDirectory}`);
}

function readSnapshot(snapshotPath) {
  let text;
  try {
    text = fs.readFileSync(snapshotPath, 'utf8');
  } catch (error) {
    if (error.code === 'ENOENT' || error.code === 'ENOTDIR') {
      throw new Error(`未找到契约快照：${snapshotPath}\n请先运行 npm run inventory 生成契约快照。`);
    }
    throw new Error(`无法读取契约快照 ${snapshotPath}：${error.message}`);
  }
  let snapshot;
  try {
    snapshot = JSON.parse(text);
  } catch (error) {
    throw new Error(`契约快照不是合法的 JSON：${snapshotPath}（${error.message}）`);
  }
  if (!isPlainObject(snapshot)) throw new Error(`契约快照格式无效（顶层必须是 JSON 对象）：${snapshotPath}`);
  return snapshot;
}

export function verifyContract({ assetDirectory = DEFAULT_ASSET_DIRECTORY, snapshotPath = DEFAULT_SNAPSHOT_PATH } = {}) {
  ensureAssetDirectory(assetDirectory);
  const snapshot = readSnapshot(snapshotPath);
  let inventory;
  try {
    inventory = JSON.parse(JSON.stringify(inventoryAssets(assetDirectory)));
  } catch (error) {
    throw new Error(`无法从官方前端资源生成契约盘点（${assetDirectory}）：${error.message}\n请确认 frontend/assets 已按 docs/building.md 提取，并与 upstream-cn.json 锁定的官方前端一致。`);
  }
  const differences = compareContracts(snapshot, inventory);
  return {
    ok: differences.length === 0,
    differences,
    inventory,
    summary: summarizeInventory(inventory),
    report: differences.length ? formatContractDifferences(differences) : '',
  };
}

function parseArguments(argv) {
  if (argv.length > 2) throw new Error('用法：node scripts/verify-contract.mjs [官方前端 assets 目录] [契约快照路径]');
  return {
    assetDirectory: argv[0] ? path.resolve(argv[0]) : DEFAULT_ASSET_DIRECTORY,
    snapshotPath: argv[1] ? path.resolve(argv[1]) : DEFAULT_SNAPSHOT_PATH,
  };
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  try {
    const result = verifyContract(parseArguments(process.argv.slice(2)));
    if (result.ok) {
      console.log(formatInventorySummary(result.inventory));
    } else {
      console.error('契约检查失败：官方前端盘点结果与契约快照不一致。');
      console.error(`当前盘点：${describeInventory(result.inventory)}`);
      console.error('');
      console.error(result.report);
      console.error('');
      console.error('请先确认官方前端来源；确认资源更新后运行 npm run inventory（或 node scripts/inventory-contract.mjs [assets 目录] [快照路径]）重新生成 tests/contracts.json。');
      process.exitCode = 1;
    }
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
