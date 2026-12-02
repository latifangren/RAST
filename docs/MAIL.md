# Mail

RAST Mail is email on your own domain, in a Gmail-like window:

- **Personal addresses.** Every account gets `username@<domain>` by itself.
- **Shared addresses.** An administrator makes a shared address such as `dev@<domain>` and gives it to accounts and groups.
- **Several addresses at once.** An account sees all the addresses it holds side by side, and sends from any of them.
- **Mail between your own addresses** stays on the server.
- **Mail from outside** arrives in any of four ways, side by side: Cloudflare Email Routing, RAST's own mail server on port 25, mailboxes elsewhere fetched over IMAP, or a mail service's webhook.
- **Mail to outside** leaves in one of three ways: Cloudflare Email Sending, any SMTP service (Gmail, Microsoft 365, Amazon SES, Mailgun, SendGrid, Brevo, Postmark, Resend, Zoho, …), or straight from this server to the recipients' mail servers, signed with DKIM.

Everything is set up in **Control Panel → Mail** (administrators). Its tiles are **Domain**, **Receiving**, **Sending** and **DNS records**.

### Which setup fits

| What you have | Receiving | Sending |
| --- | --- | --- |
| The domain's DNS on Cloudflare | Cloudflare Email Routing | Cloudflare Email Sending |
| A public IP address only (a VPS, or a home line with port 25 forwarded and open) | This server | This server (needs outgoing port 25 and a PTR record) |
| A mailbox at a hosting provider, Gmail or Outlook | Mailboxes elsewhere (IMAP) | That provider's SMTP |
| An account at Mailgun, SendGrid or Postmark | Mail service webhook | That service's SMTP |

The ways mix freely: for example Cloudflare Email Routing in, Amazon SES out.

## 1. Domain

Click **Set domain** on the Domain tile and enter the domain, for example `example.com`. RAST suggests the domain of `public_url` without its first label: `desktop.example.com` suggests `example.com`.

Every active account then has `username@example.com`. New accounts get theirs when they first open Mail, or when their first message arrives.

## 2. Receiving

**Set up → Receiving** lists the four ways with their state. Each runs on its own, and mail between the server's own addresses never needs any of them.

What RAST does with every message, whichever way it came:

- **Unknown or turned-off address:** refused (a bounce for the sender), or skipped when it was fetched.
- **Failed DMARC check:** the message goes to Spam. RAST's own server refuses it when the sender's domain asks for `p=reject`.
- **Status:** each way shows when its last message arrived, or why the last one was refused.

### Cloudflare Email Routing

The domain's DNS must be on Cloudflare, with Email Routing turned on: Cloudflare adds the MX records. A small Email Worker passes each message to RAST at `POST <public_url>/api/mail/inbound`, signed with a secret only the two of them know.

1. **Make a secret.** It is shown once. Making a new one stops mail until the Worker has the new secret.
2. **Create the Worker.** In Cloudflare, go to **Workers & Pages → Create → Worker**, paste the code RAST shows, and deploy.
3. **Add the variables.** In the Worker's **Settings → Variables and Secrets**, add:
   - `RAST_MAIL_URL` (text): the address RAST shows.
   - `RAST_MAIL_SECRET` (type *Secret*): the secret from step 1.
4. **Route the mail.** In **Email → Email Routing → Routing rules**, send the catch-all address to the Worker, or only the addresses you want. Addresses with a rule of their own (a forward to another inbox, for example) keep that rule. Cloudflare checks the specific rules before the catch-all.

The public address must reach RAST without a sign-in page in front of it. If Cloudflare Access protects the RAST site, add a bypass rule for `/api/mail/inbound`. The signature is what protects that path.

### This server (port 25)

RAST runs its own SMTP server: other mail servers hand mail for the domain straight to it. All it needs is a public IP address.

1. **Name and address.** Pick the server name (default `mail.<domain>`) and give it an `A` record (and `AAAA` for IPv6) with the public IP address. On a home connection, forward port 25 of the router to this server; some providers block incoming port 25.
2. **MX record.** Point the domain's MX at the server name: `example.com MX 10 mail.example.com`. **DNS records** shows what is set.
3. **Port 25.** RAST runs as an unprivileged service. To listen on a port below 1024 it needs `CAP_NET_BIND_SERVICE`. When the terminal helper is on, **Allow ports below 1024** adds the systemd drop-in and restarts RAST once. Otherwise RAST shows the commands to run as root:

   ```sh
   install -d /etc/systemd/system/rast.service.d
   printf '[Service]\nAmbientCapabilities=CAP_NET_BIND_SERVICE\nCapabilityBoundingSet=CAP_NET_BIND_SERVICE\n' \
     > /etc/systemd/system/rast.service.d/40-mail-port.conf
   systemctl daemon-reload && systemctl restart rast
   ```

   A port such as 2525 works without it (useful behind a port forward that maps 25 → 2525).
4. **Turn it on** with *Take mail in on this server* and Save. The dialog shows whether it listens.

Details:

- **STARTTLS** is offered with the certificate you give (for example Let's Encrypt's `fullchain.pem` and `privkey.pem`, readable by the `rast` user), or with a certificate RAST makes for the server name. Senders accept either.
- **Checks:** SPF, DKIM and DMARC are checked on every message, and the result is added as an `Authentication-Results` header. A message that fails DMARC goes to Spam, or is refused when the domain asks for `p=reject`.
- **Never a relay:** the server takes mail only for the domain's own enabled addresses (`550 5.7.1` otherwise), at most 100 recipients and the Mail size limit per message, 100 connections at once and 10 per sender address. Lines that end in a bare LF cannot end the message (SMTP smuggling).
- **Listen on** limits it to one IP address of the server; empty listens on all of them, IPv4 and IPv6.

### Mailboxes elsewhere (IMAP)

RAST signs in to mailboxes at other providers every two minutes and brings their new mail here. Nothing changes in DNS, so this works behind any NAT or firewall.

- **Provider:** presets for Gmail / Google Workspace, Microsoft 365 / Outlook, Zoho, Yahoo and iCloud, or any IMAP server (cPanel and other hosting). Gmail, Yahoo and iCloud need an app password.
- **Put the mail in:** one address, or *the address each message was sent to* (RAST reads the topmost `Delivered-To` / `X-Original-To` header, the one the provider adds, and puts the message in that one address; a message without one stays on the provider, since `To`, `Cc` and headers further down are written by the sender), useful for a catch-all mailbox at the hosting provider.
- **Leave the mail in that mailbox too:** on by default. Turned off, RAST deletes each message there after taking it.
- **Also bring the mail already there:** off by default: only mail arriving after the mailbox is added comes in. At most 200 messages per check.
- **Test sign-in** checks the details without saving; **Check now** fetches at once.

Passwords are stored sealed with the server's secret key.

### Mail service webhook

Mail services that receive mail for your domain (their MX records) can post each message to RAST:

1. **Make the address.** RAST shows `https://<public_url>/api/mail/inbound/hook/<key>` once. Making a new one stops the old one.
2. **Give it to the service:**
   - **Mailgun:** Receiving → Create route → *Forward* to the address with `/mime` added at the end.
   - **SendGrid:** Settings → Inbound Parse → add the address and tick *POST the raw, full MIME message*.
   - **Postmark:** the inbound stream's webhook, with *Include raw email content in JSON payload* on.
   - **Anything else:** `POST` the raw message as `message/rfc822`, adding `?to=address` when the headers do not say.

RAST answers `200` even for a recipient it does not have, so services stop retrying (`{"delivered":0}`). The key in the address is what protects it.

## 3. Sending

**Set up → Sending** chooses how mail to other domains leaves. Mail to the server's own addresses always stays here.

Every message goes into a **queue**: RAST tries each recipient domain, and when the other side is busy or unreachable it tries again after 5, 10, 20, 40 minutes and then every 4 hours, for up to three days. A refusal for good (`5xx`) fails at once. The sender sees *Sending…* with the reason while it waits, and *Not sent* with the reason and **Send again** when it gives up. The Sending dialog lists the waiting messages with **Try now** and **Stop**.

### Cloudflare

Cloudflare Email Sending (`smtp.mx.cloudflare.net:465`, user `api_token`):

1. Onboard the domain in **Cloudflare → Email Service → Email Sending**. Cloudflare adds the DKIM, SPF and bounce records.
2. Create an API token with **Email Sending: Edit**.
3. Paste the token into RAST.

Free Workers plans send only to verified addresses. Sending to anyone needs Workers Paid, which includes 3,000 messages a month.

### SMTP service

Choose a preset (Gmail / Google Workspace, Microsoft 365, Amazon SES, Mailgun, SendGrid, Brevo, Postmark, Resend, Zoho) or *Another SMTP server*, then enter the user name and password. Each preset fills the server, port and security and says what the user name and password are (an app password for Gmail, an API key for SendGrid and Resend, …).

The domain's SPF record must include the service, as its setup guide says.

### This server

RAST hands each message straight to the recipients' mail servers (their MX records), with opportunistic TLS, signed with the domain's DKIM key. This is the setup that needs only a public IP address. Saving makes a 2048-bit DKIM key when there is none (**Make a new key** replaces it).

What it needs, all listed under **DNS records**:

- **Outgoing port 25.** Many home and cloud networks block it. **Test** checks it by reaching Gmail's mail server.
- **A PTR record** (reverse DNS) for the server's IP address naming the server, set by whoever gives you the IP address (hosting provider or ISP). Gmail and Outlook refuse mail from addresses without one.
- **SPF:** `v=spf1 a:mail.example.com ~all` (with `include:` entries for other services you send through).
- **DKIM:** the `rast<date>._domainkey` TXT record RAST shows.
- **DMARC:** `_dmarc.example.com TXT "v=DMARC1; p=quarantine; rua=mailto:postmaster@example.com"`.

### Test and off

After saving, **Test** signs in to the SMTP service (or checks port 25). Enter an address as well and RAST sends a short message there from your own address.

**Turn off** keeps mail between the server's own addresses working; mail to other domains is then refused with a note pointing to Control Panel → Mail.

## 4. DNS records

**DNS records** lists the records the chosen ways need: MX, the server's A/AAAA, SPF, DKIM, DMARC and PTR. It compares each with what DNS holds now: *OK*, *Missing*, or *Check* with the reason (another MX, an SPF record that does not allow the server's IP, a private IP address, two SPF records, …). Values have copy buttons. DNS changes can take a while to show; **Check again** looks once more.

RAST changes nothing in DNS itself.

## Addresses

The **Addresses** list shows every address with who holds it, its number of messages, and an on/off switch:

- **Shared address.** Choose the part before `@`, a name for the `From` line (such as *Dev Team*), and the accounts and groups that hold it. Everyone holding it sees the same mailbox, with the same read and starred state. Mail they send says who wrote it.
- **Turning an address off.** It disappears from Mail, and new mail to it is refused. Its messages stay until the address is deleted.
- **Deleting an address.** Only shared addresses, and personal ones whose account is gone, can be deleted. Deleting removes the address and all its mail.

The part before `@` can use letters, digits, dots, dashes and underscores. A shared address cannot take an account's username.

## Using Mail

- **Folders:** Inbox, Starred, Sent, Drafts, All mail, Spam and Trash. **Mailboxes** filters by address.
- **Conversations:** replies thread together by their `In-Reply-To` and `References` headers, or failing that by a `Re:` subject seen in the last 45 days.
- **Search** understands `from:`, `to:`, `subject:`, `has:attachment`, `is:unread`, `is:read`, `is:starred`, `before:YYYY-MM-DD`, `after:YYYY-MM-DD` and plain words.
- **Compose** keeps a draft while you type. It handles Cc and Bcc, attachments (dropped or picked, 25 MB together) and simple formatting. Replies quote the original; forwards take its attachments along.
- **HTML mail** shows in a sandboxed frame. Scripts never run, and pictures from the web stay hidden until you choose **Show pictures**. Pictures inside the message show right away.
- **New mail** to the Inbox raises a notification for everyone holding the address.
- **Retrying:** a message that could not be sent shows **Not sent** with the reason and a **Send again** button.

## Storage and backups

| What | Where |
| --- | --- |
| Raw messages | `<data_dir>/mail/<address id>/<yyyymm>/*.eml` (mode 0600) |
| Lists, search text and state | the database (`mail_*` tables) |
| Compose attachments | `<data_dir>/mail/uploads/<account id>/` until they are sent; those a week old that no draft keeps are swept at start |

A backup with the `users` scope contains the messages under `users/mail/`. See [OPERATIONS.md](OPERATIONS.md#restoring-user-files-from-an-archive) to restore them.

## Audit

The audit log records these actions:

| Action | When |
| --- | --- |
| `mail.send` | Every message sent: the address and how many recipients, without the subject or text |
| `mail.domain` | Settings change |
| `mail.smtp` | Settings change |
| `mail.sending` | Settings change |
| `mail.server` | Settings change |
| `mail.port` | Ports below 1024 allowed |
| `mail.dkim` | New DKIM key |
| `mail.hook_key` | New webhook address |
| `mail.fetch.create` · `mail.fetch.update` · `mail.fetch.delete` | IMAP mailbox change |
| `mail.queue.cancel` | A waiting message stopped |
| `mail.inbound_secret` | Settings change |
| `mail.address.create` | Address change |
| `mail.address.update` | Address change |
| `mail.address.delete` | Address change |
