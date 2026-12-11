// The Python SDK's service launchers, bundled into the extension as text (build.mjs).
import fetchModel from "../../../python/ncompute-sdk/src/ncompute/_fetch_model.py";
import serveModel from "../../../python/ncompute-sdk/src/ncompute/_serve_model.py";
import notebook from "../../../python/ncompute-sdk/src/ncompute/_serve_notebook.py";
import type { Launchers } from "./services";

export const LAUNCHERS: Launchers = { notebook, serveModel, fetchModel };
