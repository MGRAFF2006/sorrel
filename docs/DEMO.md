# Demo: review in the Hub, undo, separate directories

These steps continue the [quick start](../README.md#quick-start) and use the
`sorrel-demo` directory it creates.

## Review in Sorrel Hub

You need Docker. The `v0.1.0-alpha.4` release includes a Compose file for the Hub API and web
UI. The flags below turn on development authentication with broad demo grants,
so the example pins both ports to `127.0.0.1`: use it only on your own machine.
Run Compose from a directory next to `sorrel-demo`, not inside it, so the
download does not dirty the checkout. The separate project name
`sorrel-demo-hub` keeps this demo from reconfiguring or stopping another Sorrel
stack on the same machine.

```sh
mkdir ../sorrel-hub && cd ../sorrel-hub &&
curl --proto '=https' --tlsv1.2 -fLO \
  https://github.com/MGRAFF2006/sorrel/releases/download/v0.1.0-alpha.4/sorrel-server.compose.yml &&
SORREL_VERSION=0.1.0-alpha.4 \
SORREL_BIND_ADDRESS=127.0.0.1 \
SORREL_HUB_PORT=3000 \
SORREL_HUB_WEB_PORT=5180 \
SORREL_HUB_AUTH=dev \
SORREL_HUB_LOCAL_DEMO=1 \
SORREL_HUB_BOOTSTRAP_GRANTS=1 \
SORREL_HUB_ALLOW_INSECURE_DEV_AUTH=1 \
docker compose -p sorrel-demo-hub -f sorrel-server.compose.yml up -d --wait
```

The ports are pinned so that values inherited from your shell cannot move the
demo away from the addresses used below. Continue only if that reports both
containers healthy. If ports 3000 or 5180 are already taken, startup fails;
stop here rather than pushing to whatever is listening.

Use a disposable repository. Submitting a lane leaves the remote refs unchanged,
so other checkouts [keep pulling](../sorrel-cli/SYNC.md) the last published snapshot.

```sh
# Back in sorrel-demo: push, then submit a lane as a review proposal
cd ../sorrel-demo &&
sorrel remote add origin http://127.0.0.1:3000 &&
sorrel push origin &&
sorrel lane create --name agent/tests &&
sorrel lane switch agent/tests &&
echo "test plan" > tests.txt &&
sorrel change create -m "Agent: add test plan" &&
sorrel lane submit --title "Add test plan" &&
sorrel lane switch lane_main
```

Open <http://127.0.0.1:5180> to see the project and its open review. To stop
the stack, run
`SORREL_VERSION=0.1.0-alpha.4 docker compose -p sorrel-demo-hub -f sorrel-server.compose.yml down`
in `../sorrel-hub`. For anything beyond a local demo, read the
[deployment guide](GETTING_STARTED.md#host-a-release-server).

## Undo, selected recording and separate directories

In `sorrel-demo` (clean working tree, on `lane_main`):

```sh
sorrel checkpoint create before-agent      # name the current recorded state
echo "bad idea" >> notes.txt
sorrel change create -m "Agent: bad idea"
sorrel undo                                # reverse the latest HEAD transition
sorrel operation log                       # every HEAD transition, newest first
sorrel checkpoint restore before-agent     # or return to a named state

mkdir docs && echo "draft" > docs/guide.md && echo "wip" > scratch.txt
sorrel change create -m "Docs only" --path docs   # scratch.txt stays unrecorded

# Give another agent its own directory on its own lane
# (needs jq: `workspace add` takes the lane id, which jq reads from the output)
LANE=$(sorrel lane create --name agent/review --json | jq -er .object.id) &&
sorrel workspace enable --apply &&         # one-time, backed-up format opt-in
sorrel workspace add "$LANE" ../agent-review
```

Checkpoints and undo cover recorded snapshots and lane pointers. They do not
save unfinished edits, ignored files, or remote state. Details:
[local recovery](../sorrel-cli/README.md#local-operations-checkpoints-and-undo),
[isolated lane directories](../sorrel-cli/README.md#isolated-lane-directories),
[selective recording](../sorrel-cli/README.md#workspace-file-selection).
