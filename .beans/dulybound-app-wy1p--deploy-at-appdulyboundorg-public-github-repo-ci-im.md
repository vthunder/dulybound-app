---
# dulybound-app-wy1p
title: Deploy at app.dulybound.org (public GitHub repo, CI image, hobby host)
status: in-progress
type: task
priority: normal
created_at: 2026-12-12T20:55:42Z
updated_at: 2026-12-12T22:10:39Z
---

Dan, 2026-12-12: public repo on GitHub, set up as the other deployments (sandmill-infra), deployed at app.dulybound.org.

- [x] DULYBOUND_COOKIE_DOMAIN (app. and users. are siblings); manager key on /data
- [x] release.yml + deploy.yml (push to main = release after the rc checks); make deploy / release
- [x] github.com/vthunder/dulybound-app (public), gitleaks clean
- [ ] sandmill-infra: apps/hobby/dulybound-app.conf, secrets/dulybound-app.env.age, keys/dokku/dulybound-app-ci.pub, README hosts table
- [ ] dokku app created, first release, TLS for app. and users.
- [x] DOKKU_SSH_KEY (RSA: the host refuses ed25519), DOKKU_KNOWN_HOSTS
- [ ] TS_OAUTH_CLIENT_ID / TS_OAUTH_SECRET (Dan), then DOKKU_HOST=100.86.117.108 (until then CI builds and pushes; make release deploys)
- [ ] _browserid TXT for users.dulybound.org and app.dulybound.org (Dan, Namecheap)
- [x] Resend: verify dulybound.org, then DULYBOUND_RESEND_KEY (Dan)

## Staging and promote (Dan, 2026-12-12)

Push to main stages (dulybound-staging at staging.dulybound.org); make promote deploys the staged image to app.dulybound.org by digest, as browserid-ng and mingo. Staging names its own session cookie (production's is set for dulybound.org and reaches it).

- [x] release.yml -> stage.yml; promote.yml + scripts/promote-plan.sh (mingo's); Makefile; README
- [x] DULYBOUND_COOKIE_NAME
- [x] sandmill-infra dulybound-staging app, first staging deploy, TLS; first promote done by hand (staged digest deployed to dulybound-app)
- [ ] Tag :production (the by-hand promote could not: no packages:write locally); the next promote.yml run does it, and apps/hobby/dulybound-app.conf needs that tag
- [ ] Staging _browserid TXT records (Dan): _browserid.users.staging and _browserid.staging
- [x] Mail: the account's send-only key, From requests@dulybound.org (app.dulybound.org is not a verified sender)
