// The page around the engine: starts it, loads mods, and draws the HUD from
// the events the engine reports. Nothing here is required by the engine; a
// different page can present the same events any way it likes.
import init, { Engine } from './pkg/client/rve_client_web.js';
import { Terminal } from './terminal.js';

const $ = (id) => document.getElementById(id);
const params = new URLSearchParams(location.search);
const clamp = (value, lo, hi) => Math.min(hi, Math.max(lo, value));

// ?radius=6   view distance in chunks
// ?seed=42    which world: each seed is a world of its own, saved separately
// ?reset      forget what was saved of this world and start it afresh
// ?save=off   do not keep this world
// ?workers=2  how many terrain workers to start (0: none)
// ?mods=tnt   comma-separated mods to load at start ("none" for none)
const radius = clamp(Number(params.get('radius') ?? 8) || 8, 2, 16);
const seed = (Number(params.get('seed') ?? 1337) || 0) >>> 0;

const clock = (hour) => `${String(Math.floor(hour)).padStart(2, '0')}:${String(Math.floor((hour % 1) * 60)).padStart(2, '0')}`;

const mods = new Map(); // id -> { state, reason, name, version, description, permissions }
let engine;
let terminal;

function fatal(message) {
  $('fatal').hidden = false;
  $('fatal').textContent = message;
}

// The steps of a tick that took long enough to mention, costliest first.
function costliest(steps) {
  const slow = steps.filter(([, ms]) => ms >= 0.1).sort((a, b) => b[1] - a[1]).slice(0, 3);
  return slow.length ? ` (${slow.map(([name, ms]) => `${name} ${ms.toFixed(1)}`).join(', ')})` : '';
}

const handlers = {
  registry(slots) {
    const bar = $('hotbar');
    bar.replaceChildren(...slots.map((slot, index) => {
      const el = document.createElement('div');
      el.className = slot.glow ? 'slot glow' : 'slot';
      el.style.background = slot.color;
      el.style.color = slot.color;
      el.title = slot.name;
      el.setAttribute('role', 'option');
      if (index < 9) {
        const key = document.createElement('span');
        key.className = 'key';
        key.textContent = index + 1;
        el.append(key);
      }
      const label = document.createElement('span');
      label.className = 'label';
      label.textContent = slot.name;
      el.append(label);
      el.addEventListener('click', () => engine.select(index));
      return el;
    }));
  },

  select(index) {
    [...$('hotbar').children].forEach((el, i) => {
      el.classList.toggle('selected', i === index);
      el.setAttribute('aria-selected', i === index);
    });
  },

  log({ source, level, text }) {
    const line = document.createElement('li');
    line.className = level;
    const from = document.createElement('span');
    from.className = 'source';
    from.textContent = `[${source}] `;
    line.append(from, text);
    $('log').append(line);
    while ($('log').children.length > 8) $('log').firstChild.remove();
    setTimeout(() => line.remove(), 15000);
    (level === 'error' ? console.error : console.log)(`[${source}] ${text}`);
  },

  announce({ text }) {
    const el = $('announce');
    el.textContent = text;
    el.classList.add('shown');
    clearTimeout(el.timer);
    el.timer = setTimeout(() => el.classList.remove('shown'), 4000);
  },

  // `id` is the mod's own name for itself, read from the manifest inside the
  // module; "?" stands for a file that could not be read that far. A loaded
  // mod also reports what its manifest says.
  mod({ id, state, reason, ...manifest }) {
    if (state === 'unloaded') mods.delete(id);
    else mods.set(id, { ...mods.get(id), ...manifest, state, reason });
    if (reason) handlers.log({ source: id, level: state === 'failed' ? 'error' : 'warn', text: `${state}: ${reason}` });
    renderMods();
  },

  terminal(screen) {
    terminal.show(screen);
  },

  'terminal-closed'({ machine }) {
    terminal.closed(machine);
  },

  stats(s) {
    window.rveStats = s;
    $('stats').textContent = [
      `${s.fps} fps · ${s.backend}`,
      `tick ${s.tickMillis.toFixed(1)} ms${costliest(s.steps)}`,
      `pos ${s.position.join(' ')}`,
      `looking at ${s.target ?? '—'}`,
      `chunks ${s.chunksDrawn}/${s.chunksMeshed} drawn · ${s.chunksLoaded} loaded`,
      s.chunksPending ? `loading ${s.chunksPending}…` : `${(s.quadsDrawn / 1000).toFixed(1)}k quads`,
      `entities ${s.entities} · mods ${s.mods} · machines ${s.machines}`,
      `${s.season}, day ${s.day} · ${clock(s.hour)}`,
    ].join('\n');
  },
};

function renderMods() {
  const list = $('mod-list');
  if (mods.size === 0) {
    const empty = document.createElement('li');
    empty.innerHTML = '<span class="empty">None loaded</span>';
    list.replaceChildren(empty);
    return;
  }
  list.replaceChildren(...[...mods].map(([id, mod]) => {
    const { state, reason, name = id, version, description, permissions = [] } = mod;
    const item = document.createElement('li');
    const label = document.createElement('span');
    label.textContent = name;
    label.title = [description, `id: ${id}`, `may use: ${permissions.join(', ') || 'nothing beyond reading the world'}`]
      .filter(Boolean).join('\n');
    if (version) {
      const tag = document.createElement('span');
      tag.className = 'version';
      tag.textContent = ` ${version}`;
      label.append(tag);
    }
    const badge = document.createElement('span');
    badge.className = `state ${state}`;
    badge.textContent = state;
    badge.title = reason;
    const remove = document.createElement('button');
    remove.textContent = '×';
    remove.title = `Unload ${name}`;
    remove.addEventListener('click', () => {
      // A mod that failed to load is unknown to the simulation.
      if (state === 'failed') handlers.mod({ id, state: 'unloaded' });
      engine.unload_mod(id);
    });
    item.append(label, badge, remove);
    return item;
  }));
}

async function loadMod(source) {
  engine.load_mod(new Uint8Array(await source.arrayBuffer()));
}

async function loadStartupMods() {
  const wanted = params.get('mods');
  if (wanted === 'none') return;
  let files;
  try {
    files = await (await fetch('mods/mods.json')).json();
  } catch {
    return; // built without mods
  }
  for (const file of files) {
    const name = file.replace(/\.wasm$/, '');
    if (wanted && !wanted.split(',').includes(name)) continue;
    const response = await fetch(`mods/${file}`);
    if (response.ok) await loadMod(response);
  }
}

function acceptDroppedMods() {
  let depth = 0;
  const show = (on) => document.body.classList.toggle('dropping', on);
  addEventListener('dragenter', (event) => { event.preventDefault(); depth++; show(true); });
  addEventListener('dragleave', () => { if (--depth <= 0) { depth = 0; show(false); } });
  addEventListener('dragover', (event) => event.preventDefault());
  addEventListener('drop', async (event) => {
    event.preventDefault();
    depth = 0;
    show(false);
    for (const file of event.dataTransfer.files) {
      if (file.name.endsWith('.wasm')) await loadMod(file);
      else handlers.log({ source: 'page', level: 'warn', text: `${file.name} is not a .wasm file` });
    }
  });
}

async function main() {
  await init();
  const world = new URLSearchParams({ seed });
  if (params.has('reset')) world.set('reset', '');
  for (const name of ['save', 'workers']) {
    if (params.has(name)) world.set(name, params.get(name));
  }
  const worker = new Worker(new URL(`./sim-worker.js?${world}`, import.meta.url), { type: 'module' });
  // The world saves itself every few seconds. Leaving the page is a good
  // moment for one more.
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) worker.postMessage('save');
  });
  worker.addEventListener('error', (event) => fatal(`The simulation worker failed: ${event.message ?? 'see the console'}`));
  engine = await Engine.start($('view'), worker, radius, (kind, detail) => handlers[kind]?.(detail));
  window.engine = engine; // for the console
  terminal = new Terminal(engine, $('view'));

  document.addEventListener('pointerlockchange', () => {
    document.body.classList.toggle('playing', document.pointerLockElement === $('view'));
  });
  renderMods();
  acceptDroppedMods();
  await loadStartupMods();
}

main().catch((error) => {
  console.error(error);
  fatal(`Could not start: ${error?.message ?? error}`);
});
