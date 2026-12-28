{ pkgs, ... }:
{
  schemaVersion = 2;
  metadata = { name = "media"; version = "1.0.0"; };
  software = with pkgs; [ ffmpeg yt-dlp jq curl python3 ];
  stdioMcp = [ ];
}
