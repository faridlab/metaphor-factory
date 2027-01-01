# Write a Factory gate

Copy [extension.py](extension.py) to a private directory outside Git. It uses only the Python 3 standard library. Adjust the absolute interpreter path if needed and keep isolated mode enabled.

1. Choose a unique name and change the description. Keep interface 1 and list only the permissions your check needs.
2. Replace the body of `run`. The sample checks for a committed `index.html` in the current directory. Use `request["check"]` for a harmless synthetic check if your real check needs other files or tools.
3. Emit one result and keep stdout free of other text. Report short findings without secrets. Exit 2 with empty stdout on an unsupported version or empty input.
4. Follow the [installation and protocol guide](../../../docs/program-extensions.md). Register the final executable and run `metaphor-factory extension check sample` with your chosen name. Review the digest after every edit.

For a notification, start with [the local file example](../notification/extension.py). It accepts a message and suppresses delivery during the protocol check.
