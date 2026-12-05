// The terminal of an in-game machine: draws the screen the simulation
// sends and passes on what is typed. The machine runs in the simulation;
// nothing of it lives here.

const $ = (id) => document.getElementById(id);

// The sixteen ANSI colours, in the order the machine numbers them.
const PALETTE = [
  '#101418', '#d0524a', '#58b85c', '#c9a13a', '#4f8fe0', '#b86ad0', '#3fb7c4', '#d5dae0',
  '#6b7684', '#ff7a6b', '#7fe08a', '#ffd257', '#7db4ff', '#dc9cf0', '#7fe3ee', '#ffffff',
];

// Keys that are not text, by KeyboardEvent.key.
const KEYS = {
  Enter: 'enter', Backspace: 'backspace', Delete: 'delete', Tab: 'tab',
  ArrowUp: 'up', ArrowDown: 'down', ArrowLeft: 'left', ArrowRight: 'right',
  Home: 'home', End: 'end', PageUp: 'pageup', PageDown: 'pagedown', Insert: 'insert',
};

export class Terminal {
  constructor(engine, view) {
    this.engine = engine;
    this.view = view;
    this.machine = null;
    this.rows = [];
    const keys = $('terminal-keys');

    keys.addEventListener('keydown', (event) => {
      if (this.machine === null || event.isComposing) return;
      if (event.key === 'Escape') {
        event.preventDefault();
        this.close();
        return;
      }
      const chord = event.ctrlKey || event.altKey || event.metaKey;
      // Pasting is the browser's business: the paste event follows.
      if (chord && event.key.toLowerCase() === 'v') return;
      let name = KEYS[event.key] ?? (/^F\d+$/.test(event.key) ? event.key.toLowerCase() : null);
      if (chord && event.key.length === 1) name = `ctrl-${event.key.toLowerCase()}`;
      else if (name && event.ctrlKey) name = `ctrl-${name}`;
      if (!name) return; // text: the input event delivers it
      event.preventDefault();
      this.send('key', name);
    });
    keys.addEventListener('input', (event) => {
      if (event.isComposing) return;
      if (keys.value) this.send('text', keys.value);
      keys.value = '';
    });
    keys.addEventListener('compositionend', () => {
      if (keys.value) this.send('text', keys.value);
      keys.value = '';
    });
    keys.addEventListener('paste', (event) => {
      event.preventDefault();
      const text = event.clipboardData?.getData('text') ?? '';
      if (text) this.send('paste', text.replace(/\r\n?/g, '\n'));
    });

    $('terminal').addEventListener('mousedown', (event) => {
      // Keep the keyboard, wherever in the terminal the player clicks.
      if (event.target.tagName !== 'BUTTON') {
        event.preventDefault();
        keys.focus();
      }
    });
    $('terminal-boot').addEventListener('click', () => this.command('boot'));
    $('terminal-safe').addEventListener('click', () => this.command('safe-boot'));
    $('terminal-off').addEventListener('click', () => this.command('shutdown'));
    $('terminal-close').addEventListener('click', () => this.close());
  }

  send(kind, text = '') {
    if (this.machine !== null) this.engine.machine_input(this.machine, kind, text);
  }

  command(kind) {
    this.send(kind);
    $('terminal-keys').focus();
  }

  // Called with every screen the simulation sends.
  show(screen) {
    if (this.machine !== screen.machine) {
      this.machine = screen.machine;
      this.rows = [];
      $('terminal-screen').replaceChildren();
      $('terminal').hidden = false;
      document.body.classList.add('terminal-open');
      document.exitPointerLock?.();
    }
    const name = screen.label ? `${screen.label} — ` : '';
    $('terminal-title').textContent = `${name}${screen.kind} ${screen.machine}`;
    const power = $('terminal-power');
    power.textContent = screen.power;
    power.className = `state ${{ on: 'loaded', off: 'unloaded', halted: 'failed' }[screen.power]}`;
    $('terminal-boot').textContent = screen.power === 'off' ? 'Switch on' : 'Restart';
    this.draw(screen);
    if (document.activeElement !== $('terminal-keys')) $('terminal-keys').focus();
  }

  // The player leaves the terminal.
  close() {
    this.send('close');
    this.hide();
  }

  // The simulation says the terminal is gone.
  closed(machine) {
    if (machine === this.machine) this.hide();
  }

  hide() {
    this.machine = null;
    $('terminal').hidden = true;
    document.body.classList.remove('terminal-open');
    $('terminal-keys').blur();
  }

  // Rebuilds the rows that changed. A row is a few spans, one per run of
  // cells with the same colours.
  draw({ width, height, text, colors, cursor }) {
    const chars = [...text];
    const element = $('terminal-screen');
    while (element.children.length < height) element.append(document.createElement('div'));
    while (element.children.length > height) element.lastChild.remove();
    for (let y = 0; y < height; y++) {
      const start = y * width;
      const cursorAt = cursor && cursor[1] === y ? Math.min(cursor[0], width - 1) : -1;
      const runs = [];
      for (let x = 0; x < width; x++) {
        let color = colors[start + x];
        // The cursor is its cell with the colours swapped.
        if (x === cursorAt) color = 0x100 | ((color & 15) << 4) | (color >> 4);
        const last = runs[runs.length - 1];
        if (last && last.color === color) last.text += chars[start + x];
        else runs.push({ color, text: chars[start + x] });
      }
      const key = runs.map((run) => `${run.color}:${run.text}`).join('\u0000');
      if (this.rows[y] === key) continue;
      this.rows[y] = key;
      element.children[y].replaceChildren(...runs.map((run) => {
        const span = document.createElement('span');
        span.textContent = run.text;
        span.style.color = PALETTE[run.color & 15];
        const background = (run.color >> 4) & 15;
        if (background !== 0 || run.color & 0x100) span.style.background = PALETTE[background];
        if (run.color & 0x100) span.className = 'cursor';
        return span;
      }));
    }
  }
}
