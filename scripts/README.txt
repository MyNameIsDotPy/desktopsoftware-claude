Maintenance and release scripts.
check-readmes.ps1 / check-docs.ps1 enforce per-folder docs and valid links.
package-release.ps1 builds the portable zip and NSIS installer and writes
SHA256SUMS. Signing is done by the core-update `sign` binary in CI.

test-elevated-start.ps1  CI only: installs the app with the widgets, updates it
                         while they run, checks its administrator
                         sign-in task, uninstalls and checks it is gone.

test-agent-elevated.ps1  Manual: builds the app with `agent-test-helper` and
                         runs the agents' elevated helper end to end (one UAC
                         prompt; the test step changes nothing).

test-runner-deelevated.ps1  Manual, from an elevated prompt: checks that agent
                         runners start de-elevated as children of Explorer,
                         with working pipes, and that cancel ends their tree
                         (whoami.exe and the stand-in only; asks first).

test-widgets.ps1         Runs the tests of the widgets program in the workflows,
                         gives a failure a second chance and reports the reason.
