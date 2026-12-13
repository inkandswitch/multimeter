# multimeter itself (`inkandswitch/multimeter`): its `.woodpecker/` holds a
# smoke pipeline. Activate the repo in Woodpecker once the org approves the
# OAuth app.
{ ... }:
{
  multimeter.repos.multimeter.github = "inkandswitch/multimeter";
}
