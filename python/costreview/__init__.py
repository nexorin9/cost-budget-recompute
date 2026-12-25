# -*- coding: utf-8 -*-
"""costreview 取数与合成数据脚本包（task 18）。

本包只含脚本化取数路径：
- synth.py     固定种子合成数据生成器（明细 CSV / 预算表 / 差异说明 / manifest）
- fetch_data.py 公开数据集下载器（固定 URL + sha256 校验 + 本地缓存，失败自动降级到 synth）

CLI 均可独立运行：python <脚本路径> ...，不要求包安装。
合成数据只固化取数与聚合的结构契约，不冒充产品边界、不作准确率来源。
"""
