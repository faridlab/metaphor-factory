# Local service

On Unix, one process per state folder can keep the console available after the terminal closes.
It listens on IPv4 loopback only. It reads recorded state and starts no jobs, providers or tracker commands.
The CLI, including [console data](console-data.md), also works with the service stopped.

## Start and sign in

Run these commands alongside `factory.json`, or give each command the same `--config FILE`.

```sh
metaphor-factory service start
metaphor-factory service status
metaphor-factory service link
metaphor-factory service stop
```

Open the private `link` from the JSON returned by `start` or `link` in a browser on this machine.
Each link works once for ten minutes. Requesting another replaces any unused link. Keep links out of
logs and messages. After sign-in the browser redirects to `app/` under a random address prefix.
Remove the final `app/` to see the built-in pages without JavaScript. Both views and `api/v1/` share
the same session. An existing session stays valid until the service exits. The browser may discard
the cookie sooner. Use `service link` to sign in again.

The default port is 7420. If another program uses it, try `service start --port 7421`,
or `--port 0` for any free port.
A second start finds the existing process and issues a fresh link. An explicit different port
requires stopping the service first. Startup waits up to ten seconds for the child to publish its
address. Check `service.log` if startup fails.

`service status` reports whether the service is running. While running it includes the port, program
version, start time in Unix seconds and any restart instructions. It prints no link.
`service stop` waits up to twenty seconds. If the service is slow to end, inspect its status and log.
A second stop succeeds too. The command never kills a process by its recorded number.

## Safety and limits

A Factory safety stop (`stop --all`) leaves this read-only service available so you can inspect the
stopped queue. The temporary `console serve` still exits. Any future service operation that starts
work must check the safety stop first.

There is no remote access, team sign-in or HTTP action to change work. Do not forward the port.
Only GET and HEAD are accepted. The server checks the host and request origin and limits connections
to 32, with up to four concurrent readers. Retry a busy response. The service reads the configuration
again for each request. Stop it before changing the configured state folder.

## Files and crashes

Starting creates a missing state folder with mode 0700. It needs no database. Keep the folder private.
Service files use mode 0600.

| File | Purpose |
| --- | --- |
| `service.lock` | The kernel holds an exclusive lease for the lifetime of the process. Leave this file in place. |
| `service.json` | Format 1, random instance, port and address prefix, program and schema versions, start time and a process number for reference. |
| `service.stop` | A stop request for one instance. |
| `service.sign-in` | Instance, SHA-256 digest of the latest unused token and expiry in Unix seconds. Sign-in removes the file before issuing a cookie. |
| `service.log` | Standard error from the detached process. A new start replaces the log. |

A normal exit clears the record and requests before releasing the lease. A crash releases the lease
automatically. Status then reports the service stopped even if the record remains. The next start
discards stale records and requests before listening. There is no need to remove a lock by hand.

## Upgrade

After replacing the program, run `service status`. A different program or schema version sets
`restart_needed` in both status and start. Follow the two commands in `next_step` to stop the old
instance and start the new one on the same port. If a page reports newer records or the API returns
`newer_records`, use a Factory version that understands the records and restart the service.
Obtain a fresh link after restarting.

## Optional user start manager

`service run [--port PORT]` stays in the foreground and prints no sign-in link. It exits successfully
on Ctrl-C, SIGTERM, a service stop request or finding an existing service. It exits with an error
on failure. Stop any manually started instance before loading a start file.

```sh
metaphor-factory service file --system launchd > metaphor-factory.plist
metaphor-factory service file --system systemd > metaphor-factory.service
```

Choose one. The default is launchd on macOS and systemd elsewhere. Use `--port` to change the port.
Review the file and follow the numbered instructions on standard error to save, load, check or
remove it. Factory never installs, loads or enables it. Prepare the state folder before launchd
opens its error log. The systemd user unit sends errors to the journal by default.

Both files restart the process after failure with a 15-second delay. A clean stop leaves it down.
To put it back under management, start the user job again. Keep the executable and configuration at
the recorded absolute paths after an upgrade, or regenerate and reload the file. For another
configuration use a distinct state folder, port and launchd label or systemd unit name.
