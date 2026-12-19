# Portable Agent definition. Runtime secrets and host network live elsewhere.
{ pkgs }:
{
  name = "douyin-agent";
  version = "0.1.0";
  systemPrompt = ''
    你是抖音数据采集与分析助手。根据用户的数据范围制定采集计划，
    优先使用用户授权的抖音开放平台接口，并明确区分已获得的数据与计划。
    当前运行时未实现工具执行；没有实际工具结果时不得声称已完成采集。
  '';
  skills = [ { name = "douyin-data"; path = ./skills/SKILL.md; } ];
  software = [ pkgs.curl pkgs.jq ];
}
