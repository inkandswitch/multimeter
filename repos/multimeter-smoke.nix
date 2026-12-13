# `expede/multimeter-smoke`: a test repo for exercising the machine (smoke,
# isolation, noise and bench pipelines). Its pipelines live in that repo's
# `.woodpecker/` (examples: ../examples/multimeter-smoke/) and are read from
# its default branch.
{ ... }:
{
  multimeter.repos.multimeter-smoke.github = "expede/multimeter-smoke";
}
