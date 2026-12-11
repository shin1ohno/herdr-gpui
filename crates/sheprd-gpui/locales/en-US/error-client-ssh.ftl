# Failures reaching a host over SSH. The "bridge" is the SSH connection
# that carries the app's traffic to Herdr on the host.

error-client-ssh-cancelled = SSH connection cancelled
error-client-ssh-closed = SSH bridge closed; check host trust, authentication, and remote Herdr installation
error-client-ssh-invalid-socket = invalid name for a socket on the host
error-client-ssh-invalid-target = invalid SSH target (options, controls, and passwords are forbidden)
error-client-ssh-known-hosts-unavailable = SSH has no user known hosts file to save the host key to
error-client-ssh-output-limit = SSH startup output exceeds limit
# $error is why, one of the error-client-ssh-failure messages.
error-client-ssh-refused = SSH bridge closed: { $error }
error-client-ssh-timeout = SSH discovery timed out
error-client-ssh-unsupported = SSH port forwarding is not supported on this platform
# iPadOS only: nothing there can start a program such as ssh.
error-client-ssh-process-unsupported = this device cannot start programs to reach a host
# iPadOS only. Known hosts are the host keys this iPad has trusted.
error-client-ssh-state-dir = no state directory to keep known hosts in
# iPadOS only. A jump host is a computer this iPad connects through to reach
# another one (OpenSSH's ProxyJump, ssh -J); its line is the authorized_keys
# line that lets this iPad through it. $bytes is the line's length.
error-client-ssh-jump-line-too-long = the jump host line would be { $bytes } bytes long; the limit is 8191
# iPadOS only. $jump counts the jump hosts from 1 in the order they are
# listed. A host and a jump host on its route that trust the same host key
# could be the same computer posing as the other, so the route is refused.
error-client-ssh-route-key-shared = jump host { $jump } and the host have the same trusted host key; trust each computer's own key
# iPadOS only. The saved hosts' routes are how this iPad reaches each saved
# host; this host is not among them.
error-client-ssh-route-unknown = this host is not among the saved hosts; save it again

# Why SSH closed the bridge, shown after "SSH bridge closed:" or on its own.
error-client-ssh-failure-auth = authentication failed; load a key into the agent or open a ControlMaster connection in a terminal
error-client-ssh-failure-herdr-missing = no Herdr is installed on the host
error-client-ssh-failure-host-key = the host key is not trusted; verify it by running ssh to the host in a terminal
error-client-ssh-failure-local-network-denied = macOS denied Sheprd access to your local network. If it just asked, allow it and try again; otherwise turn on Sheprd in System Settings › Privacy & Security › Local Network
# iPadOS only. Settings is the iPad Settings app; Local Network is its permission.
error-client-ssh-failure-local-network-denied-ipad = iPadOS denied Sheprd access to your local network. In Settings, allow Local Network for Sheprd, then try again
error-client-ssh-failure-no-route = there is no route to the host
error-client-ssh-failure-other = check host trust, authentication, and remote Herdr installation
error-client-ssh-failure-unreachable = the host is unreachable
