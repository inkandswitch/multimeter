# `expede/multimeter-smoke`: the throwaway repo used to test the machine
# while `inkandswitch/multimeter` awaits org approval. Its pipelines live in
# that repo's `.woodpecker/` (examples: ../examples/multimeter-smoke/) and are
# read from its default branch.
{ ... }:
{
  multimeter.repos.multimeter-smoke.github = "expede/multimeter-smoke";
}
