{ pkgs, ... }:
{
  schemaVersion = 1;
  metadata = {
    name = "data-scraper";
    displayName = "数据扒手";
    version = "1.0.0";
    description = "采集网页和接口数据，下载媒体并整理元数据";
  };
  engine = {
    type = "codex";
    package = pkgs.codex;
    executable = "codex";
    instructions = ./AGENTS.MD;
  };
  skills = [ ];

  software = with pkgs; [
    yt-dlp
    ffmpeg
    curl
    wget
    jq
  ];
}
