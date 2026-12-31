// Fixture application script: starts the fixture worker.
const worker = new Worker("/assets/decoder-2c8e6a41.js", { type: "module" });
worker.postMessage("start");
