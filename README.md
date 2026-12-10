# ream

Rust-native CLI for the Ream framework. Instant startup, no Node.js boot penalty.

## Install

```bash
npm install -g @c9up/ream-cli
```

## Commands

Run `ream --help` (or `ream <command> --help`) for the authoritative,
always up-to-date list. The generators and `eject` are the application's
console commands (shipped by `@c9up/ream`), forwarded by the binary like any
other; the rest is the binary's own:

```bash
# Scaffolding
ream new my-app                       # create a new Ream project
ream template kitchen-sink            # install a project template from its upstream repo

# Development
ream dev                              # dev server + whatever builds the assets, under one Ctrl-C
ream build                            # assets, then TypeScript into dist/
ream start                            # run production (spawns node)
ream test                             # the suites declared in reamrc.ts
ream repl                             # a Node REPL with the application booted

# Code generation
ream make:controller order Order      # app/order/OrderController.ts
ream make:service order Payment       # app/order/PaymentService.ts
ream make:entity order OrderItem      # app/order/OrderItem.ts
ream make:validator order CreateOrder
ream make:module order Order          # entity + controller + validator
ream make:provider Stripe
ream make:command app:provision       # commands/app-provision.ts, discovered automatically
ream make:middleware auth --stack router
ream make:event orderShipped
ream make:listener sendMail --event orderShipped
ream eject make/controller.stub       # copy a make: template into stubs/make/ to edit it

# Packages
ream add @c9up/atlas                  # install a package AND run its configure() hook
ream configure @c9up/photon           # (re-)run a package's configure() hook

# Integrations / tooling
ream mcp install                      # manage the Ream MCP server registration (.mcp.json)
ream generate:key                     # a fresh APP_KEY into .env
ream inspect                          # routes, providers, container bindings
ream list                             # every command — this binary's and the app's

# Mobile (reamrc.ts `mobile` block)
ream android:run                      # build, install and start on a device; a saved change reloads the JS
                                      # (a debug build: it names the port Chrome DevTools attaches to)
ream android:build --release          # a signed APK (--aab for the Play Store)
ream android:publish                  # an over-the-air update (@c9up/robledo), signed
ream css:compile <css> [-o table.json] # Tailwind's output into the style table orbit reads
ream generate:update-key              # the key pair updates are signed with

# Diagnostics
ream doctor                           # environment health checks
ream info                             # version info
```

Every `make:` command takes `--dry-run` (print the plan as JSON, write nothing)
and `--force` (overwrite what is there).

Anything else is dispatched to the application's console kernel with its flags
intact, so a package's commands and the app's own run the same way:

```bash
ream migrate                          # @c9up/ream, across every registered store
ream migration:run                    # @c9up/atlas
ream make:migration create_orders_table
ream schedule:list
ream provision --email you@example.com   # the app's own
```

## Build from source

```bash
cargo build --release
# Binary at target/release/ream
```

## Assets

`ream dev` runs the server and whatever builds your assets as one thing, and `ream build` builds the assets before TypeScript. Declare them in `reamrc.ts`:

```ts
export default {
  assets: {
    devServer: { command: 'pnpm', args: ['css:watch'] },
    build: { command: 'pnpm', args: ['css'] },
  },
}
```

Output is line-prefixed per process, and when one stops the other is stopped with it, together with whatever it started: `pnpm css:watch` is pnpm and the watcher behind it, and both go. A stop is a SIGTERM to the process group, then a SIGKILL for anything still there five seconds later. A Ctrl-C, or a `kill`, `docker stop` or task-runner terminate sent to `ream dev` itself, is passed on the same way, so none of them leaves an orphan watcher holding the output file or a server holding its port. Without this, an app ends up wiring `concurrently -k` itself.

Both keys are optional: with no `assets`, `ream dev` and `ream build` behave exactly as before.

For one run, `--no-assets` leaves the assets command out, and `--assets-args` appends an argument to it (one per flag, repeat it for several):

```bash
ream dev --no-assets
ream build --assets-args --minify --assets-args=--base=/public
```

## License

MIT
