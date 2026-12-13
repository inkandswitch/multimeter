# `automerge/automerge`. Its pipeline lives in that repo's `.woodpecker/`
# (example: ../examples/automerge/) and is read from its default branch.
# Runs only once the repo is activated in Woodpecker; the publisher comments
# once the inkandswitch-multimeter app is installed on the automerge org.
{ ... }:
{
  multimeter.repos.automerge = {
    github = "automerge/automerge";

    # Until .woodpecker/bench.yaml is merged to main: try it from the PR's
    # branch. Remove once merged.
    pipelineBranch = "multimeter-bench";
  };
}
