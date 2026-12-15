


# Wyvern
A declarative query language(DataQL) with a columnar analytical database , a terminal UI shell, realtime and static plotting, ml operations and bindings for Rust, C/C++, and  Python.

## Demo

**Interactive shell**

https://github.com/user-attachments/assets/76e1a011-20d8-4ddd-8353-b20fa2bd869b


**Realtime plotting**

https://github.com/user-attachments/assets/c68f1d60-34ad-4543-9a2a-374c336e406d



## What's inside 

    Crate                   Purpose
    `wyvern_parse`      Lexer, parser, AST for DataQL 
    `wyvern_storage`    Columnar, partitioned, copy-on-write storage
    `wyvern_engine`     Query execution, session, catalog, Ml runtime 
    `wyvern_plot`       Static (png/svg/gif) and realtime plots
    `wyvern_ml`         LightGBM for supervised + linfa for unsupervised
    `wyvern_shell`      Ratatui terminal UI and CLI 
    `wyvern_capi`       C ABI (`cdylib` + `staticlib`)
    `wyvern_py`         Python extensible via Py03 + maturin

## Quick start

```bash
cargo build --relese --features lightgbm 
./target/release/wyvern
```

```sql
CREATE TABLE dragons (name TEXT, power INT, element TEXT, destructive_power FLOAT);
INSERT INTO dragons VALUES ('Ember', 92, 'fire', 600), ('Rime', 88, 'frost', 500);

CREATE MODEL power_pred USING lightgbm TARGET destructive_power FEATURES * FROM dragons;

SELECT element, avg(power), predict(power_pred) FROM dragons GROUP By element;

PLOT REALTIME LINE Y power X destructive_power FOR SELECT power, destructive_power FROM dragons;
```

## Usage

```
wyvern                  Interactive shell
wyvern script.sql       run a sript ('-' reads stdin)
wyvern -c "SELECT 1"    run inline SQL 

options:
    -d, --data DIR      data folder (default $WYVERN_DATA or ./data)
    --csv               print result as CSV                      
    --no-wait           don't wait for PLOT REALTIME windows
```

Result sets go to stdout; status messages and errors go to stderr. 

```bash
# Pipe-friendly 
wyvern query.sql --csv > out.csv 
echo "SELECT count(*) FROM dragons" | wyvern -
```

## Features 
- **DataQL** — SQL-flavoured declarative language with pipelines, ML statements, and plot specifications
- **Columnar storage** — immutable snapshots, copy-on-write tables, atomic commits
- **Realtime plots** — `PLOT REALTIME` opens a live window driven by a poller thread
- **Static plots** — export to png, svg, gif with faceting, animations, and themes
- **ML** — clustering, anomaly detection, PCA, forecasting, simulation; LightGBM optional
- **Thread-safe core** — `SharedEngine` guards the engine with a mutex; safe across threads
- **Embeddable** — Rust library, C ABI, and Python wheel

## Built with
Wyvern stands on the shoulders of several excellent libraries without which it would have been ver hard to impelement it.

    Area	                Library
    Lexing	                logos
    Parsing	                chumsky
    Terminal UI	            ratatui + crossterm
    Static plotting	        plotters
    Realtime plotting	    eframe + egui_plot
    ML (pure Rust)	        linfa
    ML (optional)	        LightGBM
    Python bindings	        PyO3 + maturin

## Feature flags

    Feature     Default         Effect
    `realtime`   yes        eframe  + wint GUI stack for `PLOT REALTIME`
    `lightgbm`   no         c++ LightGBM backend (requires libclang) Note: Must be included

- *Note* - `lightgbm` flag must be included.

```bash
# Full CLI with GUI stack 
cargo build --release

# Lite CLI, no GUI crated
cargo build --release --no-default-features --features lightgbm 
```

## Build profiles 

    Profile     Panic           Use 
    `release`   abort       CLI binary, small fast 
    `lib`       unwind      C library and Python wheel (panics must be catchable)

```bash
cargo build --release           #CLI 
cargo build --profile lib -p wyvern_capi
cd wyvern_py && muturin build --profile lib 
```

The `release` profile uses `opt-level = "s` everywhere except the hot crated (`wyvern_engine`, `wyvern_storage`, `wyvern_ml`, `ndarray`, `linfa-clustering`, `rayon-core`), which are `opt-level = 3`.


## Embedding

### Rust

```toml
wyvern_engine = { path = "wyvern_engine", default-features = false }
```

```rust
use wyvern_engine::{Engine, SharedEngine};

let mut db = Engine::in_memory();
db.execute("CREATE TABLE t (id INT, v DOUBLE)")?;

for threshold in [10.0, 50.0, 100.0] {
    let rs = db.query(&format!("SELECT count(*) FROM t WHERE v > {threshold}"))?;
    println!("{threshold}: {}", rs.row(0)[0]);
}

// Share across threads: the mutex is held per statement
let shared = SharedEngine::new(db);
let workers: Vec<_> = (0..4).map(|i| {
    let e = shared.clone();
    std::thread::spawn(move || {
        e.query(&format!("SELECT avg(v) FROM t WHERE id % 4 = {i}")).unwrap().to_string()
    })
}).collect();
```

### C / C++

```bash
cargo build --profile lib -p wyvern_capi --features lightgbm --features realtime
cargo install cbindgen
cbindgen --crate wyvern_capi --lang c -o wyvern.h
```

```c
#include "wyvern.h"

int main(void) {
    WyvernDb *db = wyvern_open(NULL);
    wyvern_exec(db, "CREATE TABLE t(a INT, b TEXT); INSERT INTO t VALUES (1,'x'),(2,'y')");

    WyvernResult *r = wyvern_query(db, "SELECT a, b FROM t ORDER BY a");
    for (size_t i = 0; i < wyvern_result_rows(r); i++) {
        char *b = wyvern_result_cell(r, i, 1);
        printf("%lld %s\n", (long long)wyvern_result_i64(r, i, 0), b ? b : "NULL");
        wyvern_string_free(b);
    }

    wyvern_result_free(r);
    wyvern_close(db);
}
```

Errors are thread-local: call `wyvern_last_error()` after a NULL/-1 return. A C++ RAII wrapper is in `wyvern_capi/wyvern.hpp`.

### Python

```bash
pip install maturin
cd wyvern_py
maturin develop --profile lib --features lightgbm --features realtime
```

```python
import wyvern, pandas as pd

db = wyvern.Db("./data")
db.execute("CREATE TABLE t(id INT, v DOUBLE)")
db.execute("INSERT INTO t VALUES " + ",".join(f"({i},{i**0.5})" for i in range(1000)))

rs = db.query("SELECT id, v FROM t WHERE v > 20")
df = pd.DataFrame(rs.to_columns())
```

`execute` and `query` release the GIL while running.


## Plotting

```sql
-- Static: writes a file
PLOT line Y power FOR SELECT power FROM dragons
SAVE 'dragons.png' DPI 200;

-- Realtime: opens a window, refreshed every second
PLOT REALTIME line Y power
  REFRESH 1s WINDOW 5m KEEP 10000
  FOR SELECT power FROM dragons;
```

Realtime plots run on a background thread. In scripts, `wyvern` waits for the window to close unless you pass `--no-wait`. In the TUI, the window opens in a child process via `maybe_run_viewer()`. On macOS, realtime plots in embedded hosts (C/Python) return the "needs its own process" error; static plots work everywhere.

## Workspace layout

```
wyvern_parse/     lexer, parser, AST
wyvern_storage/   columnar storage, snapshots, temporal
wyvern_engine/    execution, session, catalog, ML, plot bridge
wyvern_plot/      static renderers, realtime viewer, poller
wyvern_ml/        algorithms, pipelines, LightGBM feature
wyvern_shell/     ratatui shell + CLI (bin: wyvern)
wyvern_capi/      C ABI, cbindgen header, C++ wrapper
wyvern_py/        PyO3 extension (module: wyvern)
```

Contributing
Wyvern is open source and contributions are welcome. If you run into an error, find a bug, or have a question, please open an issue — reports are genuinely helpful, even small ones. If you're interested in the project and want to get involved, feel free to join in; there's plenty of room for new ideas, fixes, docs, and features.

## Status 
Early development. The storage, engine, shell, and bindings are usable; the ML and plotting surface is still growing. Expect breaking chnges in DataQl syntax and the C/Python APIs untill 1.0.
Ml supports LightGBM Operations and some unsupervised learning functionality like anomaly detection, clustering, and reduction.

## License 
MIT

