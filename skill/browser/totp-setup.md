# 2FA setup key (when your user offers one)

Stored as field `totp`, it lets `bx totp <site>` make the codes, so login step 4 in SKILL.md needs nothing from your user.

1. Show them how to get it (`send_to_user`). Apple Passwords shows codes but not the key:
   - On a Mac: Passwords, File, Export All Passwords…; copy the site's `OTPAuth` cell (`otpauth://…`), then delete the CSV and empty the Bin (it holds every password).
   - Or on the site: its 2FA settings, set up the authenticator app again, "setup key" under the QR code. They add that same key to Apple Passwords (the site's entry, Set Up Verification Code, Enter Setup Key), then finishes on the site with a code from Passwords.
   - Other authenticator apps: an `otpauth://` export, or the site route above.
2. `request_secret` (`delivery: "file"`), one field `totp` (the link or the key); `bx secret set <site> totp --file <path>`; delete the file.
3. Check it matches their phone: `request_secret` with one field `code` (what their app shows now), `bx totp <site> --check <path>`, delete the file. `"match": false`: tell them; usually another site's key, or a new key their phone doesn't have yet.
