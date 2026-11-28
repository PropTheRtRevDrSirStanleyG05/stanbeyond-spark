// STANBEYOND Spark — headless Three.js -> GLB exporter (glb-tab).
//
// Contract: the input file is an ES module exporting
//   export function createScene(THREE) { ... return scene; }
// The runner imports it, runs GLTFExporter in binary mode, writes a .glb.
//
// Usage (from a directory where `three` is installed):
//   npm install three
//   node export_glb.mjs <code.mjs> <out.glb>
//
// `three` must be resolvable from the runner's directory: the runner
// imports 'three' and 'three/addons/exporters/GLTFExporter.js', so run
// it from a directory containing node_modules/three, or set NODE_PATH.
// This is a Node-only step: it needs no browser, no GPU, no DOM.
// GLTFExporter in recent three versions runs in plain Node for
// geometry/material-only scenes (no textures fetched from URLs).

// Node has no browser FileReader, but three's GLTFExporter uses one
// when writing the binary blob. Minimal polyfill backed by Blob.arrayBuffer().
if (typeof globalThis.FileReader === 'undefined') {
  globalThis.FileReader = class FileReader {
    constructor() {
      this.result = null;
      this.onload = null;
      this.onloadend = null;
      this.onerror = null;
    }
    _done() {
      if (typeof this.onload === 'function') this.onload({ target: this });
      if (typeof this.onloadend === 'function') this.onloadend({ target: this });
    }
    readAsArrayBuffer(blob) {
      blob
        .arrayBuffer()
        .then((buf) => {
          this.result = buf;
          this._done();
        })
        .catch((e) => {
          if (typeof this.onerror === 'function') this.onerror(e);
        });
    }
    readAsDataURL(blob) {
      blob
        .arrayBuffer()
        .then((buf) => {
          this.result =
            'data:application/octet-stream;base64,' +
            Buffer.from(buf).toString('base64');
          this._done();
        })
        .catch((e) => {
          if (typeof this.onerror === 'function') this.onerror(e);
        });
    }
  };
}

import * as THREE from 'three';
import { GLTFExporter } from 'three/addons/exporters/GLTFExporter.js';
import { writeFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const [codePath, outPath] = process.argv.slice(2);
if (!codePath || !outPath) {
  console.error('usage: node export_glb.mjs <code.mjs> <out.glb>');
  process.exit(2);
}

const mod = await import(pathToFileURL(codePath).href);
if (typeof mod.createScene !== 'function') {
  console.error('model code must export function createScene(THREE)');
  process.exit(3);
}
const scene = mod.createScene(THREE);
if (!(scene instanceof THREE.Scene)) {
  console.error('createScene(THREE) must return a THREE.Scene');
  process.exit(4);
}

const exporter = new GLTFExporter();
const glb = await exporter.parseAsync(scene, { binary: true });
writeFileSync(outPath, Buffer.from(glb));
console.log(`wrote ${outPath} (${glb.byteLength} bytes)`);
