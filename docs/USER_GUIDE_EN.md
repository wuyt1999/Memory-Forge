# Memory Forge user guide

[Home](../README_EN.md) · [中文](USER_GUIDE.md) · [Security](../SECURITY.md)

This guide covers the unofficial Windows x64 edition. The Chinese screenshots use synthetic data. Atlas and Orchid are fictional servers. The example hostname cannot be used to connect.

<a id="connect"></a>

## 1. Choose a source

For v1.0.0 on Windows x64, compare the SHA-256 of `Memory-Forge-v1.0.0-windows-x64.zip` with the digest from a trusted source. Extract it to a new directory and start `Memory Forge.exe`. Keep the previous installation separate. Check the edition label in About. Windows needs WebView2 Runtime.

![First launch with local access unchecked](images/welcome.png)

- **Local browsing** — Select a local, absolute Codex root such as `C:\Demo\.codex` containing `sessions`, then choose **Allow read-only access**. Do not select the sessions subdirectory. Links and reparse points in the path are rejected.
- **Local editing** — Verify the path, enable edits and choose **Allow reading and editing**. Changing the folder resets the write option.
- **SSH only** — Skip access to local Codex sessions. You can revisit the choice in Settings.

### Connect a Linux server

1. Prepare a Windows OpenSSH client and an ordinary remote user with access to the Codex directory. The server must already support SSH and SFTP.
2. Open **Manage remote servers** from the source menu. Choose **Add SSH server** or **Import SSH config**.
3. To import, select **Import from local ~/.ssh/config**, preview one static alias and choose **Save snapshot**. Include the identity file path only if needed. Changes to your original config do not propagate automatically.
4. Check the account and remote root, typically `~/.codex` under the remote user’s home. Saving the profile does not connect.

A minimal direct alias looks like this. Replace the sample values with approved connection details. Do not overwrite your existing configuration.

```sshconfig
Host atlas
    HostName atlas.example.invalid
    User demo
    Port 22
    IdentityFile ~/.ssh/demo_ed25519
    IdentitiesOnly yes
```

The importer does not execute commands or expand Include, Match, wildcard or jump-host rules. Do not bypass a required proxy or jump host. Ask your administrator about supported access.

![SSH profiles and connection controls](images/servers.png)

Click **Connect** and then **Match local public keys**. For a file identity, prepare an Ed25519 private key and its matching sidecar public key, e.g. `demo_ed25519.pub`. OpenSSH uses the private key. Never paste its contents into the app. For Windows SSH Agent, load the key first and choose the correct fingerprint if multiple identities appear.

The host and port must have a trusted entry in your local `known_hosts`. Confirm the host fingerprint independently with the administrator and verify your user key before choosing **Verify and connect**. If a fingerprint changes, stop and investigate. Only after checking the change should you revoke the old trust under **Connection settings → Advanced settings**. Revocation leaves personal SSH files in place.

| Before switching | After switching |
|---|---|
| ![Atlas selected](images/atlas.png) | ![Orchid selected](images/switch.png) |

Choose another verified server in the top-left source selector to disconnect the previous one and connect to the new target. Disconnect manually before verifying a new server. Resolve drafts first and stay connected during writes.

<a id="browse"></a>

## 2. Browse and search

![Project groups, messages and a single expanded reply](images/sessions.png)

- Remote titles load first. Project discovery runs in the background. Opening a conversation loads its contents on demand.
- Search titles, project names or IDs first. To scan bodies, enable the message-content option and choose **Search all sessions**. This reads more data over SSH. Results may be incomplete if some records could not be checked.
- Remote conversations open at the latest messages by default. Scroll to load more or jump to the beginning or end.
- Toggle an individual reply or turn off **Collapse GPT replies by default** in Settings. Disable **Hide untitled remote sessions** to reveal entries by ID or filename. Refresh if the title index is unavailable. Hiding never deletes a session.
- Reading `.jsonl.zst` decompresses data without rewriting the source. Compressed records and native local Codex archives are read-only. File compression is separate from model context compaction.

<a id="edit"></a>

## 3. Edit and restore

Use a disposable thread for your first test. **Local and remote edits change the source recording.** Explicit action buttons submit directly. Do not expect a second Windows confirmation.

1. Check the source, project and conversation. Wait until the task finishes. Expand an assistant reply before editing it.
2. Double-click editable text or use the pencil. Compare it with the original. Press Esc to cancel or Ctrl+S for an ordinary save.
3. The app checks the record, updates matching representations where supported and reads back the result. Remote edits, clears and restores use an on-demand helper requiring Python 3 and compatible Linux locks, leases and permissions.
4. Check the saved text in Memory Forge. Reopen the thread in Codex. If necessary, reconnect the Codex host only after checking that all other tasks on that host have finished.

![Compare original and edited text](images/editing.png)

The read-only indicator describes the browsing channel. Eligible remote messages have a separate guarded write path. Opening the editor or backup panel can trigger a brief occupancy check. Saving does not regenerate replies, change separate memories or rewrite a previously compacted model summary.

### If Codex holds the file

Leaving a conversation may not release the file. Avoid killing processes or moving the recording. **Temporarily archive and save** is limited to eligible, idle remote sessions and non-empty edits. It requires a compatible Codex host and Python `websocket-client`. Pinned, child or parent sessions with registered children, and sessions whose state cannot be verified, may be refused.

The button authorizes a single archive and unarchive cycle followed by a stability wait and renewed checks. Allow about a minute. The list order may change. Stay connected, leave the target closed in Codex and do not retry while the operation runs. Ctrl+S cannot trigger archiving.

### Recovery

For local changes, open edit history and restore the affected message. Clearing history does not undo the edit.

For remote sessions, select **Restore backup** in the conversation header. Check the target, backup time and number. **Back up and restore** replaces the **entire session** after backing up the current version. Consider newer messages before restoring. **Back up and clear** clears one message’s contents.

![Backup selection and whole-record replacement warning](images/restore.png)

If the result is unknown, stop writing. Refresh or reconnect, then check the session ID, actual text, backups and archive state. Do not retry blindly or manually edit the database. **Reviewed, resume writes** only clears a local warning. It does not repair a file or replay a request.

<a id="faq"></a>

## 4. Troubleshooting

| Symptom | What to check |
|---|---|
| Config import fails | Use a regular UTF-8 file with no linked path components. Check for unsupported directives. |
| Missing key or host | Check the sidecar key or Agent identity and the host and port in known_hosts. Verify the fingerprint independently. |
| Session changed | Refresh the list and reopen the record. Compare the current contents before reapplying changes. |
| Readable but not editable | Check compression, archive status, local authorization, ownership, Python and filesystem support. Do not loosen permissions for everyone. |
| Codex still gives an old answer | File contents, UI state and model context can differ. Check the text and explicitly restate the correction in your next turn. |
| Upgrade or removal | Back up settings and recordings first. Extract a new version separately. Removing program files neither erases stored data nor undoes edits. See [data handling](../SECURITY.md). |
