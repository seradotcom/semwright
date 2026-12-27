- Windows: Semwright starts when other programs have access to `AppData`, such as an installed
  desktop app or a sandbox account that may read. Semwright closes its own settings folder to them.
  Settings that another account can change are still refused, and the message now says which account
  has that access.
