# Contributing to SteamShelve

Open an issue before starting a large change so we can agree on the scope.
For vulnerabilities, follow the [security policy](SECURITY.md).

Fork the repository and create a branch from `main`. Keep each pull request
focused on one change. Describe what changed and how you tested it.

## Development

- Keep Linux and Windows builds working.
- Put shared logic in `crates/core`. Keep UI code in `crates/gui` and command-line
  handling in `crates/cli`.
- Add focused tests for changes in behavior. Use synthetic Steam data in a
  temporary folder. For manual CLI tests, point `--steam-dir` at that folder.
- Keep personal Steam files, API keys, cloud credentials and setup exports out
  of commits, issues and screenshots.
- After changing dependencies, run `bash packaging/licenses/build.sh` and include
  the updated `THIRD-PARTY-LICENSES.txt`.

Run the [workspace checks](README.md#build-from-source) before submitting.
CI runs them on Linux and Windows.

Contributions use the project's [GNU General Public License](LICENSE), version 3
or any later version.
