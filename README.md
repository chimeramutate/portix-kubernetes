# portix-kubernetes

Kubernetes for [Portix](https://portix.netlify.app/): pick a server, watch it connect, then browse the cluster and read its logs. It's a Portix extension built with [portix-extension](https://github.com/chimeramutate/portix-extension).

## What it does

- **Servers** are cards, as Portix shows SSH profiles, with a search box:
  - **This computer**: your kubeconfig (`~/.kube/config` or `$KUBECONFIG`).
  - **SSH profiles** you allow: open the profile in Portix, then **Advanced**, and tick **Kubernetes may run its commands here**. A profile marked for Kubernetes in Portix's Flutter app counts too. kubectl then runs on that server over Portix's own SSH, with the profile's saved password or key and its jump host. No user name or address is ever shown.
  - **Kubeconfig files** you add, for example one downloaded from Rancher, a k3s `k3s.yaml` or one from your cloud. Portix keeps where the file is; it is never copied or changed.
  - **Rancher** logins with a local user's name and password. The password is sent to Rancher once and not kept; the token Rancher returns sits in a kubeconfig per cluster in Portix's private folder, readable by you only. When the token expires, you type the password again. Removing the connection logs it out of Rancher and deletes the files.
- **Connecting** checks the server, kubectl and the cluster (by listing its namespaces), one step after another. A step that fails stays on screen with why, and **Try again**.
- **Browsing** works like a cluster browser: at the left, the context, the namespace (or **All namespaces**), and the sections:
  - **Cluster**: Overview (nodes ready, pods by state, warning events), Nodes, Namespaces, Events.
  - **Workloads**: Pods, Deployments, StatefulSets, DaemonSets, Jobs, CronJobs.
  - **Network**: Services, Ingresses, HPAs.
  - **Config**: ConfigMaps, and Secrets by name and type only; their values are never read.
  - **Storage**: PVCs, PVs.
  - Each is a table you can search, with what is failing or not ready in color. Only the rows in view are drawn, so long lists stay quick.
- **A deployment or statefulset** opens from its table: how many pods are ready, up to date and available and how it rolls out, then tabs for its pods (click one for its log), where it is reached, its containers and ports, a statefulset's storage, its conditions, and its **YAML** as the cluster has it. Two changes, each asked first: **Redeploy** replaces its pods one by one, and **Scale** sets its number of pods (0 to 100). Ticked ones in the table are redeployed together.
- **Logs** open in tabs, each with its own namespace and pod:
  - A tab shows the logs of **all the namespace's pods** at once, in time order. The time and the pod and container have their own columns, and error and warning lines are colored.
  - Clicking a pod in **Pods**, or picking one in the tab, shows that pod and one of its containers.
  - The time can be the newest 2000 lines, the last 5 minutes, hour or 24 hours, or from a time you type (UTC). **Live** adds new lines every 2 seconds. Cmd+F finds text in the log.

## How it reaches your clusters

It runs **your own `kubectl`**, through Portix: on your computer with the `process:exec` capability, and on a server you allowed with `ssh:exec`, where Portix quotes every argument for the server's shell. The extension never reads a kubeconfig, a token or a password itself. For a kubeconfig file or a Rancher cluster, each command gets `--kubeconfig <file>` first.

`extension.toml` lists each command it may run, exactly, and Portix refuses anything else. All of them only read, except the two a deployment's or statefulset's page offers, which run only once you confirm them:

```text
kubectl version --client -o json
kubectl --context * version -o json --request-timeout=10s
kubectl config get-contexts -o name
kubectl config current-context
kubectl --context * get nodes|namespaces|persistentvolumes -o json
kubectl --context * --namespace * get <kind> -o json
kubectl --context * get <kind> --all-namespaces -o json
kubectl --context * --namespace * get secrets -o custom-columns=NAMESPACE:…,NAME:…,TYPE:…,CREATED:… --no-headers
kubectl --context * --namespace * logs * --container * --timestamps --tail 2000
kubectl --context * --namespace * logs --selector portix-any!=x --all-containers --prefix --ignore-errors --timestamps --tail 2000
kubectl --context * --namespace * logs * --all-containers --prefix --timestamps --tail 2000
kubectl --context * --namespace * get deployment|statefulset * -o json|yaml
kubectl --context * --namespace * rollout restart deployment|statefulset *     # Redeploy, confirmed
kubectl --context * --namespace * scale deployment|statefulset * --replicas *  # Scale, confirmed
```

`<kind>` is one of pods, deployments, statefulsets, daemonsets, jobs, cronjobs, services, ingresses, horizontalpodautoscalers, configmaps, persistentvolumeclaims or events, written in `extension.toml` as `pods|deployments|…`: exactly one of those words. Secrets come with only their namespace, name, type and age; `get secrets -o json` is not allowed, so their values never reach the extension.

The `logs` commands also come with `--since *` or `--since-time *` before `--tail`. The selector `portix-any!=x` matches every pod, as no pod has that label, so one call reads a whole namespace; once the pods are known, each pod is read on its own instead, up to 8 at once, so one slow pod does not hold up the rest. On a server, `echo portix-connected` checks that it answers. The Rancher login runs `kubectl --kubeconfig * create --raw` on Rancher's login and logout addresses, with the name and password in a private file, never on the command line, and `kubectl --kubeconfig * get --raw /v3/clusters` to list the clusters.

`kubectl` must be on your PATH, or on the server's; `/opt/homebrew/bin` and `/usr/local/bin` are found even when Portix is opened from the Dock.

## Install

From Portix: **Extensions → Store → Kubernetes → Install**. Version 0.1.6 and later need Portix 0.1.2 or later.

From source:

```sh
rustup target add wasm32-wasip2
cargo build --target wasm32-wasip2 --release
cp target/wasm32-wasip2/release/portix_kubernetes.wasm extension.wasm
```

Then use **Extensions → Install dev extension…** in Portix and choose this folder.

## Publish a version

```sh
portix-extension package . --url https://github.com/chimeramutate/portix-kubernetes/releases/download/v0.1.6/kubernetes-0.1.6.tar.gz
```

Upload the `.tar.gz` to the GitHub release `v0.1.6`, then put the printed entry in [`portix-extensions`](https://github.com/chimeramutate/portix-extensions).
