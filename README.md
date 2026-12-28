# Pandora Launcher

Work in progress

## Features
- (Optional) sandboxing, to prevent mods from harming your system
- Cross-instance file syncing (options, saves, etc.) (https://youtu.be/wb5EY2VsMKg)
- Mod deduplication when installed through launcher (using reflinks or hard links)
- Secure account credential management using platform keyrings
- Uncapped live game log output
- Content browser providing mods from Modrinth and CurseForge
- Unique approach to modpack management (https://youtu.be/cdRVqd7b2BQ)
- Native application (no Electron/Tauri)
- No third-party metadata servers (no downtime, no delay when MC updates)
- Automatic redaction of sensitive information (i.e. access tokens) in logs

## Command Line
```sh
# Launch an instance, optionally joining a world, server or realm
pandora_launcher --run-instance "My Instance"
pandora_launcher --run-instance "My Instance" --world "New World"
pandora_launcher --run-instance "My Instance" --server play.example.com
pandora_launcher --run-instance "My Instance" --realm 1234567

# Use a different account for this launch, by username or uuid
pandora_launcher --run-instance "My Instance" --account Steve

# These don't open the launcher
pandora_launcher list
pandora_launcher list --json
pandora_launcher kill "My Instance"
```

- `--world` takes the name of the folder inside `saves`, which can differ from the name shown ingame
- Joining on launch needs a version of Minecraft that supports it (1.20 and above)
- The exit code is 0 if successful. If the launcher is already open, `--run-instance` returns once the launch has started, not once the game is running

## FAQ

### Discord Server

https://pandora.moulberry.com/discord

### Where can I suggest a feature/report a bug?

Please use GitHub issues.

### Why should I use Pandora over other launchers?

1. If you like one of the features above
2. If you like the general design/ux of the launcher, personally I find it very easy to use
3. The launcher is designed to be performant, from storage space to cpu and memory usage

### Will Pandora be monetized?

Unlikely, for a few reasons:
- I believe that it is wrong for launchers to be monetized without distributing revenue back to mod creators that give the launcher value in the first place. Since I don't have the infrastructure to be able to redistribute revenue to mod creators, this is a big barrier.
- Dealing with monetization takes a lot of (ongoing) work, probably more work than creating the launcher itself.
- I personally dislike advertisements.

## Instance Page
![Instance Page](https://raw.githubusercontent.com/Moulberry/PandoraLauncher/refs/heads/master/screenshots/instance.png)
