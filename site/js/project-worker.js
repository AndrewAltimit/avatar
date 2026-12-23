/* Worker behind project.html: reads dropped files and runs the wasm lint + stats off the main
 * thread, so a few-hundred-MB package doesn't freeze the page.
 *
 * in:  { files: [{ path, file }], label } | { sample: true, label }
 * out: { progress: text } … then { report } or { error }
 */

const V = new URL(import.meta.url).search || '';

const IMAGE = /\.(png|jpe?g|psd|tga|bmp|tiff?|exr)$/i;
/** Texture size and alpha come from the image header; the pixels never matter. */
const IMAGE_HEAD_BYTES = 256 * 1024;
const BATCH = 32;

const post = msg => self.postMessage(msg);

self.onmessage = async ({ data }) => {
  let checker = null;
  try {
    post({ progress: 'Loading the checker…' });
    const wasm = await import(new URL('../wasm/avatar_web_analyzer.js' + V, import.meta.url).href);
    await wasm.default({ module_or_path: new URL('../wasm/avatar_web_analyzer_bg.wasm' + V, import.meta.url) });
    checker = new wasm.ProjectChecker();

    if (data.sample) checker.add_sample();
    const files = data.files || [];
    const packages = files.filter(f => /\.unitypackage$/i.test(f.path));
    const loose = files.filter(f => !/\.unitypackage$/i.test(f.path));

    for (const { file, path } of packages) {
      post({ progress: `Unpacking ${path.split('/').pop()}…` });
      checker.add_package(new Uint8Array(await file.arrayBuffer()));
    }
    for (let i = 0; i < loose.length; i += BATCH) {
      post({ progress: `Reading files… ${i.toLocaleString()} of ${loose.length.toLocaleString()}` });
      const batch = loose.slice(i, i + BATCH);
      const buffers = await Promise.all(batch.map(({ file, path }) =>
        (IMAGE.test(path) ? file.slice(0, IMAGE_HEAD_BYTES) : file).arrayBuffer()));
      buffers.forEach((b, j) => checker.add_file(batch[j].path, new Uint8Array(b)));
    }

    post({ progress: 'Checking…' });
    post({ report: JSON.parse(checker.analyze(data.label)) });
  } catch (e) {
    post({ error: e?.message || String(e) });
  }
};
