# Ncompute for VS Code

Run the script or project folder you are editing on your group's computers, without leaving the
editor.

- **Run on My Group** (the cloud button in the editor's title bar, or right-click a `.py`, `.js`,
  `.mjs`, `.cjs` or `.sh` file): sends the script to a computer of your group that has room and
  shows its log in an Output channel as it runs.
- **Run Folder on My Group** (right-click a folder): sends the project folder. Its entry is
  `main.py`, `train.py`, `run.py`, `app.py`, `index.js` and the like, or the only script at its top,
  or the one you pick. Its `requirements.txt` (or `package.json`) is installed once for the group.
  Version control, virtual environments, `node_modules`, `.env` files and keys are never sent; the
  `ncompute.exclude` setting leaves out more.
- **Jobs** view (the Ncompute icon in the activity bar): your groups' recent jobs. Click one for its
  log. Right-click for its result, **Save Output Files** (the files it wrote, into
  `ncompute-outputs/` in your workspace), **Cancel** and **Copy Job ID**.
- **Start a Notebook on My Group**: JupyterLab on a computer of the group, for you only, opened in
  your browser. Notebooks are saved in its folder; **Stop and Keep Files** keeps them.
- **Share an AI Model with My Group**: downloads a model from Hugging Face once for the group and
  serves an OpenAI-compatible API (`http://127.0.0.1:<port>/v1`) that everyone in the group can use
  from their own computer.
- Services (notebooks, models, a web app run with `ncompute run --serve PORT`) show **Open**,
  **Copy Address** and **Stop and Keep Files** in the Jobs view.

## Requirements

The Ncompute app, running and signed in on this computer, in at least one group. The extension
talks only to the app (its local API, with the token the app writes for you); the app does the
rest. The same jobs appear in the app and in `ncompute jobs`.

## Settings

| Setting | |
|---|---|
| `ncompute.group` | The group to use (its name). Empty: your only group, or you are asked. |
| `ncompute.computers` | Run only on these computers of the group. Empty: any that has room. |
| `ncompute.cpu`, `ncompute.memory` | What a job asks for (default 1 core, `2 GiB`). |
| `ncompute.exclude` | More files to leave out of a folder (glob patterns). |
| `ncompute.outputFolder` | Where **Save Output Files** puts files (default `ncompute-outputs`). |

## Development

```sh
npm install                 # at the repository root (npm workspaces)
npm run -w apps/vscode build
npm run -w apps/vscode test # unit tests, including parity with the Python CLI's job settings
npm run -w apps/vscode typecheck
```

Press F5 in VS Code with this folder open to start an Extension Development Host. The integration
test drives the extension in a real VS Code against an e2e agent (see `tests/e2e/README.md`):

```sh
node test/integration/run.mjs C:\dev\ncompute-e2e\agent-a\agent.json
```

`npm run package` builds `ncompute-<version>.vsix` (needs `@vscode/vsce`).
