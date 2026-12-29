# Takes the job's token for the forge out of this process and what it starts. The runner gives it to every step.
# mise would even send it to GitHub.
foreach ($name in 'GITHUB_TOKEN', 'GH_TOKEN', 'GITHUB_API_TOKEN', 'MISE_GITHUB_TOKEN', 'FORGEJO_TOKEN', 'GITEA_TOKEN', 'ACTIONS_RUNTIME_TOKEN', 'ACTIONS_ID_TOKEN_REQUEST_TOKEN') {
    Remove-Item "env:$name" -ErrorAction Ignore
}
