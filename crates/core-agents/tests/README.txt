crates/core-agents/tests/
=========================

Integration tests of core-agents.

  system_live.rs  calls each read-only system tool against this PC (Windows
                  only) and checks the shape of the answer, never specific
                  hardware. Nothing is changed; when the PC can't give the
                  data, a test returns early instead of failing.
  standins/       the stand-in runner CLI and its fixtures (see
                  standins/README.txt)
