# portix-kubernetes

Kubernetes for [Portix](https://portix.netlify.app/): pick a server, watch it connect, then read the logs of a namespace's pods or of one pod. It's a Portix extension built with [portix-extension](https://github.com/chimeramutate/portix-extension).

## What it does

- **Servers** are cards, as Portix shows SSH profiles, with a search box:
  - **This computer**: your kubeconfig (`~/.kube/config` or `$KUBECONFIG`).
  - **SSH profiles** you allow: open the profile in Portix, then **Advanced**, and tick **Kubernetes may run its commands here**. A profile marked for Kubernetes in Portix's Flutter app counts too. kubectl then runs on that server over Portix's own SSH, with the profile's saved password or key and its jump host. No user name or address is ever shown.
  - **Kubeconfig files** you add, for example one downloaded from Rancher, a k3s `k3s.yaml` or one from your cloud. Portix keeps where the file is; it is never copied or changed.
  - **Rancher** logins with a local user's name and password. The password is sent to Rancher once and not kept; the token Rancher returns sits in a kubeconfig per cluster in Portix's private folder, readable by you only. When the token expires, you type the password again. Removing the connection logs it out of Rancher and deletes the files.
- **Connecting** checks the server, kubectl and the cluster, one step after another. A step that fails stays on screen with why, and **Try again**.
- **Logs** open in tabs, each with its own namespace and pod:
  - Picking a namespace shows the logs of **all its pods** at once, in time order, each line naming its pod and container.
  - Clicking a pod narrows the tab to that pod and one of its containers.
  - The time can be the newest 2000 lines, the last 5 minutes, hour or 24 hours, or from a time you type (UTC). **Live** adds new lines every 2 seconds. Cmd+F finds text in the log.
- **Pods** are listed at the left with their status; one in CrashLoopBackOff, or not ready, stands out.

## How it reaches your clusters

It runs **your own `kubectl`**, through Portix: on your computer with the `process:exec` capability, and on a server you allowed with `ssh:exec`, where Portix quotes every argument for the server's shell. The extension never reads a kubeconfig, a token or a password itself. For a kubeconfig file or a Rancher cluster, each command gets `--kubeconfig <file>` first.

`extension.toml` lists each command it may run, exactly, and Portix refuses anything else. All of them only read, so it can't change a cluster:

```text
kubectl version --client -o json
kubectl --context * version -o json --request-timeout=10s
kubectl config get-contexts -o name
kubectl config current-context
kubectl --context * get namespaces -o json
kubectl --context * --namespace * get pods -o json
kubectl --context * --namespace * logs * --container * --timestamps --tail 2000
kubectl --context * --namespace * logs --selector portix-any!=x --all-containers --prefix --ignore-errors --timestamps --tail 2000
```

The `logs` commands also come with `--since *` or `--since-time *` before `--tail`. The selector `portix-any!=x` matches every pod, as no pod has that label, so one call reads a whole namespace. On a server, `echo portix-connected` checks that it answers. The Rancher login runs `kubectl --kubeconfig * create --raw` on Rancher's login and logout addresses, with the name and password in a private file, never on the command line, and `kubectl --kubeconfig * get --raw /v3/clusters` to list the clusters.

`kubectl` must be on your PATH, or on the server's; `/opt/homebrew/bin` and `/usr/local/bin` are found even when Portix is opened from the Dock.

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
portix-extension package . --url https://github.com/chimeramutate/portix-kubernetes/releases/download/v0.1.3/kubernetes-0.1.3.tar.gz
```

Upload the `.tar.gz` to the GitHub release `v0.1.3`, then put the printed entry in [`portix-extensions`](https://github.com/chimeramutate/portix-extensions).
