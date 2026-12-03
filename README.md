# portix-kubernetes

Kubernetes for [Portix](https://portix.netlify.app/): pick a context and a namespace, see the pods, and open a pod's logs. It's a Portix extension built with [portix-extension](https://github.com/chimeramutate/portix-extension).

## What it does

- **Contexts** come from your kubeconfig, and the current one is selected first.
- **Connect via SSH…** adds a server: kubectl runs there through your own `ssh`, with your keys, `ssh-agent` and `~/.ssh/config` (no passwords). Its contexts show as `name (via server)`. A user name or an address is never shown; an alias from `~/.ssh/config` is.
- **Log in to Rancher…** takes the Rancher address and an API token (Rancher → Account → API Keys). The clusters the token may see join the list as `name (Rancher)`. The token is kept in a kubeconfig per cluster in Portix's private folder (readable by you only), as Rancher's own kubeconfig download keeps it; **Log out of Rancher** deletes them.
- **Add kubeconfig…** adds a kubeconfig file, for example one downloaded from Rancher, a k3s `k3s.yaml` or one from your cloud. Its contexts join the list as `name (file.yaml)`. Portix remembers the file until you remove it; the file itself is never copied or changed.
- **Pods** are listed with their status, ready count, restarts, age and node. A pod in CrashLoopBackOff, or one that isn't ready, stands out.
- **Logs:** click a pod to see the last 500 lines of its first container.

## How it reaches your clusters

It runs **your own `kubectl`** on your computer, with your kubeconfig, through Portix's `process:exec` capability. It doesn't use SSH, and the extension never reads the kubeconfig or any token itself. For a file you added, each command gets `--kubeconfig <file>` first. The file's path is kept with the `storage` capability, and the view shows only its name.

`extension.toml` lists each command it may run, exactly. Portix refuses anything else:

```text
kubectl config get-contexts -o name
kubectl config current-context
kubectl --context * get namespaces -o json
kubectl --context * --namespace * get pods -o json
kubectl --context * --namespace * logs * --container * --tail 500
```

The same commands also run with `--kubeconfig *` in front, for a file you added or a Rancher cluster, and as `ssh -o BatchMode=yes -o ConnectTimeout=10 ? -- kubectl …` for a server. There every name is a `?`: one plain word that cannot start with `-`, so nothing but these commands can run on the server. The Rancher login also runs `kubectl --kubeconfig * get --raw /v3/clusters` to list the clusters.

None of this uses Portix's SSH or SFTP profiles.

All of these only read, so it can't change a cluster. `kubectl` must be on your PATH; `/opt/homebrew/bin` and `/usr/local/bin` are found even when Portix is opened from the Dock.

## Install

From Portix: **Extensions → Store → Kubernetes → Install**.

From source:

```sh
rustup target add wasm32-wasip2
cargo build --target wasm32-wasip2 --release
cp target/wasm32-wasip2/release/portix_kubernetes.wasm extension.wasm
```

Then use **Extensions → Install dev extension…** in Portix and choose this folder.

## Publish a version

```sh
portix-extension package . --url https://github.com/chimeramutate/portix-kubernetes/releases/download/v0.1.0/kubernetes-0.1.0.tar.gz
```

Upload the `.tar.gz` to the GitHub release `v0.1.0`, then put the printed entry in [`portix-extensions`](https://github.com/chimeramutate/portix-extensions).
