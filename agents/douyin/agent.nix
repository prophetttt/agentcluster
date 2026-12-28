{ pkgs, ... }:
{
  schemaVersion = 2;
  metadata = {
    name = "douyin-agent";
    displayName = "抖音数据分析";
    version = "1.0.0";
    description = "分析用户授权的抖音数据";
  };
  software = with pkgs; [
    curl
    jq
  ];
}
