# Recorded GitHub responses

Responses recorded from the GitHub REST API (`GET /repos/{owner}/{repo}/pulls/{number}`) and
from the GitHub MCP server's `pull_request_read` and `list_pull_requests` tools, used by the provider tests in
`src/providers/github.rs`. They are what the hosts returned, with two changes: repository and
user names are replaced (`acme/app`, `contributor`, `maintainer`), and the REST payloads are cut
down to the fields a client can reasonably depend on. Field names, nesting and value types are
untouched, so a test that reads them reads what GitHub sends.

| File | Recorded from |
| --- | --- |
| `rest_pull_request_from_fork.json` | REST, an open pull request whose head is in a fork |
| `rest_pull_request_merged.json` | REST, a squash-merged pull request from a branch of the repository |
| `rest_pull_request_not_found.json` | REST, HTTP 404 for a number that is not a pull request |
| `mcp_list_pull_requests.json` | MCP `list_pull_requests`, filtered by `head` |
| `mcp_pull_request_read_get.json` | MCP `pull_request_read`, `method: get` |
| `mcp_pull_request_read_get_check_runs.json` | MCP `pull_request_read`, `method: get_check_runs` |
| `mcp_pull_request_read_get_status.json` | MCP `pull_request_read`, `method: get_status` |
| `mcp_pull_request_read_get_review_comments.json` | MCP `pull_request_read`, `method: get_review_comments` |

The MCP server reports a missing pull request as a tool error with the text
`failed to get pull request: GET https://api.github.com/repos/acme/app/pulls/99999: 404 Not Found []`.
