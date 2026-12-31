# Format and adapter facts

## Tern SDK

- **Authority:** official Tern Plugin SDK documentation.
- **Source:** https://docs.stencil.so/tern/reference/api-window.html
- **Fact:** “The window context runs `window.luau` in every Tern window on the machine, each window with its own VM per plugin, on that window’s UI thread.”
- **Fact:** “Because it shares the UI thread, its budgets are short: 50 ms per call (including running the entry at load), 4 ms for chrome formatters and `available` checks.”
- **Installed SDK source:** `/home/q/dev/qol/.worktrees/tern-omp-dashboard/DEV-capitalism-slave-tern-omp-dashboard/.superpowers/runtime/tern-omp-tools-types-final/tern.d.luau:1713-1759`.
- **Fact:** “One whiteboard edit: `op` decides which fields it takes, and any other field fails it.”
- **Fact:** “add: rect, ellipse, diamond, triangle (x, y, w, h, text); text (x, y, text; w wraps it); arrow (from_shape or from_point, to_shape or to_point, text); ... image (path, x, y; w).”
- **Fact:** “Style (add, style): palette name or #rrggbb (fill "none" clears it), outline width, dash, opacity 0-1, font size, text align and valign, ink size, arrow heads, route straight|curve|elbow.”

## draw.io

- **Authority:** official draw.io file-format documentation.
- **Source:** https://www.drawio.com/docs/reference/file-format/
- **Fact:** “A draw.io diagram file (`.drawio`) is an XML document. The root element `mxfile` contains one `diagram` element per page.”
- **Fact:** “Each page contains an `mxGraphModel` with the cells of the page: layers, shapes, connectors and groups.”
- **Fact:** “`root` lists all cells of the page, and each cell names its parent in `parent`.”
- **Fact:** “`source`, `target` | IDs of the cells that the ends of a connector are connected to.”
- **Fact:** “`style` is a list of `key=value` pairs, separated by `;`.”

## Excalidraw+

- **Authority:** official Excalidraw+ SDK documentation.
- **Source:** https://plus.excalidraw.com/docs/sdk/codebase/json-schema
- **Fact:** “The Excalidraw data format uses plaintext JSON.”
- **Fact:** “`elements` | An array of objects representing excalidraw elements on canvas.”
- **Fact:** “`appState` | Additional application state/configuration.”
- **Fact:** “`files` | Data for `image` elements.”

## Eclipse Layout Kernel

- **Authority:** official Eclipse ELK documentation.
- **Source:** https://eclipse.dev/elk/documentation/tooldevelopers/graphdatastructure/jsonformat.html
- **Fact:** “The JSON graph format has five basic elements: nodes, ports, labels, edges, and edge sections.”
- **Fact:** “All elements, except labels, must have an id that uniquely identifies them.”
- **Fact:** “A graph is actually nothing more than a simple node whose children are the top-level nodes of the graph.”
- **Fact:** “Many layout algorithms don’t support hyperedges.”
