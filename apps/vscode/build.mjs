// Bundle the extension into dist/extension.js (CommonJS, as VS Code loads it). The Python SDK's
// service launchers are bundled as text, so the extension starts the same notebook and model
// servers as `ncompute notebook` and `ncompute model`.
import * as esbuild from "esbuild";

const production = process.argv.includes("--production");
const options = {
  entryPoints: ["src/extension.ts"],
  bundle: true,
  outfile: "dist/extension.js",
  format: "cjs",
  platform: "node",
  target: "node20",
  external: ["vscode"],
  loader: { ".py": "text" },
  sourcemap: !production,
  minify: production,
  logLevel: "info",
};
if (process.argv.includes("--watch")) {
  await (await esbuild.context(options)).watch();
} else {
  await esbuild.build(options);
}
