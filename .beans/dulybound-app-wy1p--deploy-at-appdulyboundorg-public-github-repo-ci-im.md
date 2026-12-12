---
# dulybound-app-wy1p
title: Deploy at app.dulybound.org (public GitHub repo, CI image, hobby host)
status: in-progress
type: task
priority: normal
created_at: 2026-12-12T20:55:42Z
updated_at: 2026-12-12T20:55:52Z
---

Dan, 2026-12-12: public repo on GitHub, set up as the other deployments (sandmill-infra), deployed at app.dulybound.org.

- [x] DULYBOUND_COOKIE_DOMAIN (app. and users. are siblings); manager key on /data
- [x] release.yml + deploy.yml (push to main = release after the rc checks); make deploy / release
- [x] github.com/vthunder/dulybound-app (public), gitleaks clean
- [ ] sandmill-infra: apps/hobby/dulybound-app.conf, secrets/dulybound-app.env.age, keys/dokku/dulybound-app-ci.pub, README hosts table
- [ ] dokku app created, first release, TLS for app. and users.
- [ ] Repo secrets/vars: DOKKU_SSH_KEY, DOKKU_HOST, DOKKU_KNOWN_HOSTS (me); TS_OAUTH_CLIENT_ID / TS_OAUTH_SECRET (Dan: not readable anywhere here)
- [ ] _browserid TXT for users.dulybound.org and app.dulybound.org (Dan, Namecheap)
- [ ] Resend: verify dulybound.org, then DULYBOUND_RESEND_KEY (Dan)
