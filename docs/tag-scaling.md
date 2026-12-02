# Tag 工程量换算

在「Tag → 编辑所选 Tag → 工程量换算」启用换算，选择线性或平方根，输入原始量程、工程量程和发布类型。工程单位和设备数据类型在「基本信息」页填写。例如，原始量程 0 至 1000 映射到工程量程 0 至 10 时，原始值 250 以线性方式得到 2.5，以平方根方式得到 5。Tag 属性仍可查看设备原始值。

使用所选发布类型显示实时值、绘制趋势及对外发布。默认类型为 `Double`，也可选 `Float` 或 16/32/64 位整数。原始、工程量程的下限均需小于各自上限。上下限读数钳位可独立选择。平方根模式遇到低于原始下限的读数时，开启下限钳位会返回工程下限，关闭时该读数标为 Bad。超出发布类型可表示范围的读数也会标为 Bad。

可写 Tag 接受工程量输入。界面确认时同时显示工程量和即将发送的设备值。输入超出工程量程会直接拒绝，钳位选项只用于读取。整数设备值按最近整数取整，正好在中点时远离零。写入后的显示以设备读回为准，例如 73.06 对应整数 731，读回工程量可为 73.10。

换算适用于标量数值。整数原始端点必须为可表示的整数，64 位整数限制在 Double 可精确表示每个整数的范围内。整数发布值按最近整数舍入，正好位于中点时远离零。端点会转换为所选发布类型，发布后的上下限必须仍然可区分。

在 JSON 中用可选的 `scaling` 保存配置，其中 `method` 默认为 `linear`，也可填 `square_root`。 `output_type` 默认 `Double`。通过 CSV 更新时保留该点原有换算配置。OPC UA 将缩放 Tag 发布为 `AnalogItemType`，提供只读 `EURange`。单位文字也可通过 `EngineeringUnits` 读取。[OPC UA 模拟量规范](https://reference.opcfoundation.org/specs/OPC-10000-8/5.3.2.3)

可打开 [模拟温度换算示例](../examples/simulator-scaling.wirehub.json)，对比同一温度源的摄氏和华氏读数。[PTC Tag Scaling](https://support.ptc.com/help/kepware/kepware_server/en/kepware/server/scaling.html)
