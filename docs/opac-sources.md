# OPAC / 书目数据源备查

用途：按 ISBN（优先）或“书名 + 作者 + 出版社”查询书目记录，重点获取 **中图法分类号（CLC）**、出版社、出版年等字段，作为 LLibrary 分类与元数据补全的参考源。

> 中图法分类号通常出现在 MARC 的 `686`（中图法分类号）或 `690`（当地分类号）字段。不同馆的字段和展示方式不完全一致，查询结果需要人工或规则校验。本文只记录入口，不保证各站点长期可用；查询前请确认站点的 robots、使用条款和访问频率限制。

## 查询优先级

1. **ISBN**：最稳定。优先从 EPUB OPF / AZW3 EXTH / 版权页 CIP 获取；LLibrary 详情页支持手动补录。
2. **书名 + 作者 + 出版社**：去掉副标题、丛书名、卷次、译者后再做模糊匹配；作者只取第一作者，出版社做别名归一。
3. 命中书目后，取 MARC `686/690` 或详情页的“中图法分类号”，不要仅凭标题关键词推断。

## 国内 OPAC / 书目源

| 来源 | 入口 | 说明 |
| --- | --- | --- |
| 中国国家图书馆 · 文津搜索 | <https://find.nlc.cn/> | 国家书目发现系统，适合按 ISBN/书名查馆藏与书目信息 |
| 中国国家图书馆 OPAC（Aleph） | <https://opac.nlc.cn/F> | 传统 OPAC；Aleph 检索页通常可用 `find_code=ISBN&request=<isbn>` 形式 |
| CALIS 联合目录 | <http://opac.calis.edu.cn/> | 高校联合目录，MARC 质量较高；部分功能可能需要机构权限 |
| 全国图书馆参考咨询联盟 | <http://www.ucdrs.superlib.net/> | 聚合多家图书馆，ISBN/书名检索方便，适合做交叉验证 |
| 清华大学图书馆 · 水木搜索 | <https://discovery.lib.tsinghua.edu.cn/> | 发现系统；传统 OPAC：<https://opac.lib.tsinghua.edu.cn/> |
| 北京大学图书馆 | <https://discovery.lib.pku.edu.cn/> | 传统 OPAC：<https://opac.lib.pku.edu.cn/> |
| 上海图书馆 | <https://discovery.library.sh.cn/> | 传统 OPAC：<https://opac.library.sh.cn/> |
| 浙江大学图书馆 | <https://opac.zju.edu.cn/> | 可按 ISBN 查馆藏与分类 |
| 复旦大学图书馆 | <https://opac.fudan.edu.cn/> | 可按 ISBN/书名查馆藏 |
| 南京大学图书馆 | <https://opac.nju.edu.cn/> | 可按 ISBN/书名查馆藏 |
| 中山大学图书馆 | <https://opac.sysu.edu.cn/> | 可按 ISBN/书名查馆藏 |
| 武汉大学图书馆 | <https://opac.lib.whu.edu.cn/> | 可按 ISBN/书名查馆藏 |
| 国家科技图书文献中心（NSTL） | <https://www.nstl.gov.cn/> | 科技类文献检索与原文传递，适合补充科技书 |
| 中国科学院文献情报中心 | <http://www.las.ac.cn/> | 科技书目与机构馆藏 |
| 豆瓣读书 | <https://book.douban.com/> | 有书名/作者/出版社/ISBN，通常没有中图法号；适合做字段校验 |
| 孔夫子旧书网 | <https://search.kongfz.com/> | 旧书 ISBN、版次、出版社信息较多；无中图法号 |

## 海外 / 开放数据源

| 来源 | 入口 | 说明 |
| --- | --- | --- |
| WorldCat | <https://search.worldcat.org/> | 全球联合目录；可检索 ISBN，常见 LCC/DDC，中图法号不一定有 |
| Library of Congress | <https://catalog.loc.gov/> | 美国国会图书馆目录，LCC/DDC 权威 |
| Open Library | <https://openlibrary.org/> | 开放书目数据；API：`https://openlibrary.org/api/books?bibkeys=ISBN:<isbn>&format=json&jscmd=data` |
| Google Books API | <https://www.googleapis.com/books/v1/volumes> | `?q=isbn:9787559838179`；免费额度适合逐本查询，字段以英文书目为主 |
| ISBNdb | <https://isbndb.com/> | 商业 API，`GET https://api2.isbndb.com/book/{isbn}`，需要 API Key |
| BnF（法国国家图书馆） | <https://catalogue.bnf.fr/> | 法语/欧洲书目；支持 SRU |
| K10plus（德国联合目录） | <https://kxp.k10plus.de/> | 支持 SRU：`https://sru.k10plus.de/gvk?version=1.1&operation=searchRetrieve&query=pica.isb%3D{isbn}&maximumRecords=5&recordSchema=picaxml` |
| CiNii Books（日本） | <https://ci.nii.ac.jp/books/> | 日文书目；可按 ISBN 检索 |
| National Library of Australia | <https://catalogue.nla.gov.au/> | 澳洲国家书目 |
| Hong Kong Public Libraries | <https://webcat.hkpl.gov.hk/> | 香港公共图书馆目录 |
| National Library Board Singapore | <https://catalogue.nlb.gov.sg/> | 新加坡国家图书馆目录 |
| 台湾国家图书馆 | <https://aleweb.ncl.edu.tw/> | 台湾书目；ISBN 入口：<https://isbn.ncl.edu.tw/> |
| 台湾大学图书馆 | <https://tulips.ntu.edu.tw/> | 台湾高校馆藏 |

## 推荐采集流程

```text
ISBN 存在
  ├─ 国家图书馆 / CALIS / 联盟 / 高校 OPAC
  ├─ 海外源交叉验证
  └─ 命中后取 MARC 686/690，记录来源 URL + 抓取时间 + 置信度
ISBN 缺失
  ├─ 书名 + 作者 + 出版社 模糊匹配
  ├─ 命中后再回到 ISBN 查询，避免只凭书名定类
  └─ 仍失败：本地中图法关键词/LLM 候选，标记为“推断值”
```

## 工程建议

- **缓存**：建议为 `(isbn, source)` 建缓存表，保存原始响应摘要、分类号、命中状态和时间，避免重复请求。
- **限速**：同一站点串行请求，加入 1–3 秒间隔和退避；不要并发抓取 OPAC。
- **可追溯**：每条自动补全的分类号记录来源（NLC/CALIS/…）和置信度；人工确认后写入 `clc_manual`。
- **可回退**：外部源失败不能阻塞扫描和索引；分类仍保留当前规则分类和“未分类”。
- **合规**：优先使用官方 API/SRU；网页查询仅做低频、按需查询；遵守 robots.txt、版权和站点条款。

## LLibrary 中的实现

- 入口：Web 端 `/classify`，CLI `llibrary classify --scope missing` 或 `--scope all`。
- 默认只启用 **CALIS 联合目录 ISBN API**：先按 ISBN 搜索，再取 MARC 的 `690/686` 子字段作为中图法分类号。实测样例 `9787508626017 → K834.787`、`9787508651910 → F713.87`、`9787508616438 → F121`。
- 未默认启用的源：国图、清华、北大、上海图书馆、浙江大学仍保留在默认列表中，但 `enabled=false`。在本机实测中：浙大返回 HTTP 403，国图/北大连接超时，清华/上海图书馆 DNS 解析失败；不同网络环境结果可能不同，可在 JSON 中启用或替换 URL。
- 自定义源（不改代码）：设置 `OPAC_SOURCES_FILE` 指向 JSON 文件。HTML 源的 `url` 必须包含 `{isbn}` 占位符；`delay_ms` 可覆盖全局最小间隔。`kind` 支持 `html`（默认）和 `calis`。

```json
[
  {
    "id": "calis",
    "name": "CALIS 联合目录 ISBN API",
    "url": "https://opac2.calis.edu.cn/prod-api/opac/codex/ekb/opac",
    "delay_ms": 800,
    "enabled": true,
    "kind": "calis"
  },
  {
    "id": "nlc",
    "name": "中国国家图书馆 OPAC",
    "url": "https://opac.nlc.cn/F?func=find-b&find_code=ISBN&request={isbn}",
    "delay_ms": 3000,
    "enabled": false,
    "kind": "html"
  }
]
```

- 限速：`OPAC_MIN_INTERVAL_MS`（默认 3000）是 HTML 源的最小间隔；`OPAC_CALIS_INTERVAL_MS`（默认 800）是 CALIS API 的最小间隔。实际等待会再加 0–25% 随机抖动；同一源通过信号量串行，不同源之间并发。
- 分批：待处理 ISBN 按轮询分给各源，例如 50 个 ISBN + 6 个源，每源约 8–9 个；每个源内部按间隔依次请求。
- 解析：先解析搜索页的“中图法分类号/分类号/MARC 686/690”，找不到时尝试跟踪 `func=full-set-set`/`full-record` 详情链接再解析一次。
- 缓存：命中结果写入 `opac_cache(isbn, source)`；再次运行直接使用缓存，不再请求站点。未命中/错误不写入缓存，下次任务会重试。
- 反爬处理：429/403、验证码/人机验证页会作为该源该条目的错误记录，不影响其他源和作品；单源连续失败 3 次会在本轮任务中停用，剩余作品改试其他源。任务页提供每个源的请求/命中/错误/跳过统计，便于判断哪个源不可用。
- 任务控制：`/classify` 页面可停止正在运行的长任务；已完成的统计、未命中数和错误数会保留在最近任务中。
- 分类写回：只更新 `clc_manual = 0` 的作品；`A7` → `A711` 视为细化，`A711` → `A7` 不降级；冲突分类以 OPAC 为准并记录为更新。

## 常用检索式速查

```text
WorldCat:        https://search.worldcat.org/search?q=isbn:9787559838179
Google Books:    https://www.googleapis.com/books/v1/volumes?q=isbn:9787559838179
Open Library:    https://openlibrary.org/api/books?bibkeys=ISBN:9787559838179&format=json&jscmd=data
K10plus SRU:     https://sru.k10plus.de/gvk?version=1.1&operation=searchRetrieve&query=pica.isb%3D9787559838179&maximumRecords=5&recordSchema=picaxml
CiNii Books:     https://ci.nii.ac.jp/books/search?q=9787559838179
BnF:             https://catalogue.bnf.fr/
```

> 中国大陆部分高校/公共图书馆 OPAC 可能需要登录、验证码或仅限校园网访问；海外站点也可能被网络环境限制。实现时应把“不可达”当作正常失败并记录，而不是让整批查询失败。
