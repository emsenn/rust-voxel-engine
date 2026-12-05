// A terrain worker. The simulation worker starts a few of these and hands
// them chunks to generate and mesh; see `rve-jobs-web`.
import init, { start } from './pkg/jobs/rve_jobs_web.js';

// Jobs posted before the module is ready are held here.
const early = [];
self.onmessage = (event) => early.push(event);

await init();
start(); // installs the real `onmessage`
for (const event of early) self.onmessage(event);
