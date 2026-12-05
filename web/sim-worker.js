// The simulation worker. All the logic is in the wasm module; this script
// loads it and bridges the gap while it loads.
import init, { start } from './pkg/sim/rve_sim_web.js';

// Messages posted before the module is ready are held here. The handler is
// installed synchronously so that none can slip past.
const early = [];
self.onmessage = (event) => early.push(event);

await init();
const seed = Number(new URL(self.location.href).searchParams.get('seed')) >>> 0;
start(seed); // installs the real `onmessage`
for (const event of early) self.onmessage(event);
