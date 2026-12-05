// The simulation worker. All the logic is in the wasm module; this script
// loads it, opens the world's store and bridges the gap while they load.
import init, { start } from './pkg/sim/rve_sim_web.js';
import { openStore } from './store.js';

// Messages posted before the module is ready are held here. The handler is
// installed synchronously so that none can slip past.
const early = [];
self.onmessage = (event) => early.push(event);

const params = new URL(self.location.href).searchParams;
const seed = Number(params.get('seed')) >>> 0;

// Each seed is a world of its own, kept in its own database. Without one
// (private browsing, `save=off`) the world lasts as long as the page.
let store;
if (params.get('save') !== 'off') {
  try {
    store = await openStore(`rve-world-${seed}`, params.has('reset'));
  } catch (error) {
    console.warn('This world will not be saved:', error);
  }
}

// Terrain is generated and meshed by other workers, as many as leave a
// processor each for this one and for the page. `workers=0` keeps that
// work here, between ticks.
const spare = (self.navigator?.hardwareConcurrency ?? 4) - 2;
const workers = params.has('workers') ? Number(params.get('workers')) >>> 0 : Math.min(Math.max(spare, 1), 6);

await init();
start(seed, store, workers); // installs the real `onmessage`
for (const event of early) self.onmessage(event);
