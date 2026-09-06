import { useEffect, useRef, useState } from "react";
import { AutoComplete, Button, Checkbox, Form, Input, Space, Spin, Typography, message } from "antd";
import { CloudOutlined, DeleteOutlined } from "@ant-design/icons";
import { api, AccountRow } from "../api";
import { useStore } from "../store";

export default function Login() {
  const login = useStore((s) => s.login);
  const autoLoggingIn = useStore((s) => s.autoLoggingIn);
  const cancelAutoLogin = useStore((s) => s.cancelAutoLogin);
  const reloginMode = useStore((s) => s.reloginMode);
  const setReloginMode = useStore((s) => s.setReloginMode);
  const [form] = Form.useForm();
  const [loading, setLoading] = useState(false);
  const [accounts, setAccounts] = useState<{ user: string; officialId?: string }[]>([]);
  const [rememberPwd, setRememberPwd] = useState(true);
  const [autoLogin, setAutoLogin] = useState(false);
  /** 当前已预填密码对应的账号（用于忽略 AutoComplete 的空值/重复 onChange） */
  const filledUserRef = useRef<string | null>(null);
  /**
   * 上次由程序预填进密码框的值。用来区分"预填的密码"和"用户手输的密码"——
   * 只有前者可以在账号变化时被清掉。仅靠 filledUserRef 判断不够：用户手输
   * 密码后编辑账号名（补一位数字、切到另一个没存密码的账号），
   * authGetSaved 返回 null 就再也填不回来，手输内容被无声清空（历史 bug）。
   */
  const filledPwdRef = useRef<string | null>(null);
  /** 密码框当前内容是否被用户手输过（异步回填到达时不得覆盖手输内容） */
  const pwdEditedRef = useRef(false);

  /** 下拉建议 = 会话账号 ∪ 记住密码的账号（右上角"退出"的账号仍在登录窗可快速再登） */
  const refreshSuggestions = async () => {
    const [list, remembered] = await Promise.all([
      api.accountsList().catch(() => [] as AccountRow[]),
      api.authRememberedUsers().catch(() => [] as string[]),
    ]);
    const rows: { user: string; officialId?: string }[] = (list ?? []).map((r) => ({
      user: r.user,
      officialId: r.officialId ?? undefined,
    }));
    for (const u of remembered ?? []) {
      if (!rows.some((r) => r.user === u)) rows.push({ user: u });
    }
    setAccounts(rows);
  };

  useEffect(() => {
    (async () => {
      const [, last, rem, auto] = await Promise.all([
        refreshSuggestions(),
        api.settingGet("last_user").catch(() => null),
        api.settingGet("remember_pwd").catch(() => null),
        api.settingGet("auto_login").catch(() => null),
      ]);
      // QQ 式默认：记住密码默认勾选（除非用户明确关闭过）
      const r = rem !== "0";
      setRememberPwd(r);
      setAutoLogin(auto === "1");
      // 未保存密码的账号点"登录"：预填该账号、光标落密码框（该账号本无存密码）
      const reloginUser = useStore.getState().reloginUser;
      if (reloginUser) {
        useStore.setState({ reloginUser: null });
        form.setFieldValue("username", reloginUser);
        form.setFieldValue("password", "");
        filledUserRef.current = null;
        filledPwdRef.current = null;
        pwdEditedRef.current = false;
        setTimeout(() => document.getElementById("login-password")?.focus(), 60);
        return;
      }
      // QQ 式预填：上次账号；记住密码时连密码一起填，可直接点登录
      if (last) {
        form.setFieldValue("username", last);
        if (r) {
          try {
            const pwd = await api.authGetSaved(last);
            if (pwd) {
              form.setFieldValue("password", pwd);
              filledUserRef.current = last;
              filledPwdRef.current = pwd;
              pwdEditedRef.current = false;
            }
          } catch (e) {
            void message.error(`读取已存密码失败：${String(e)}`);
          }
        }
      }
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 单独删除某条历史（不触发选择）；若删的是已预填密码的账号，同步清空密码框
  const removeAccount = async (u: string, e: React.MouseEvent) => {
    e.stopPropagation();
    e.preventDefault();
    try {
      await api.accountRemove(u);
      if (filledUserRef.current === u) {
        filledUserRef.current = null;
        filledPwdRef.current = null;
        pwdEditedRef.current = false;
        form.setFieldValue("password", "");
      }
      await refreshSuggestions();
      void message.success(`已删除历史记录 ${u}`);
    } catch (err) {
      void message.error(String(err));
    }
  };

  // 记住密码：关闭时联动关闭自动登录（密码框保持不动，登录成功后才清除已存密码）
  const toggleRememberPwd = (checked: boolean) => {
    setRememberPwd(checked);
    void api.settingSet("remember_pwd", checked ? "1" : "0").catch(() => {});
    if (!checked && autoLogin) {
      setAutoLogin(false);
      void api.settingSet("auto_login", "0").catch(() => {});
    }
  };

  // 自动登录勾选：仅决定"下次启动"是否自动登录（依赖记住密码）
  const toggleAutoLogin = (checked: boolean) => {
    setAutoLogin(checked);
    void api.settingSet("auto_login", checked ? "1" : "0").catch(() => {});
  };

  const onFinish = async (values: { username: string; password: string }) => {
    setLoading(true);
    try {
      await login(values.username.trim(), values.password, rememberPwd);
      void message.success("登录成功");
    } catch (e) {
      void message.error(`登录失败：${String(e)}`);
    } finally {
      setLoading(false);
    }
  };

  return (
    <div
      style={{
        height: "100vh",
        display: "flex",
        flexDirection: "column",
        alignItems: "center",
        justifyContent: "center",
        background: "#fff",
        padding: "0 32px",
      }}
    >
      <CloudOutlined style={{ fontSize: 38, color: "#2f8af8" }} />
      <Typography.Title level={4} style={{ margin: "10px 0 2px" }}>
        蓝奏云优享版
      </Typography.Title>
      <Typography.Text type="secondary" style={{ fontSize: 13 }}>
        登录你的优享版账号
      </Typography.Text>

      {autoLoggingIn ? (
        <div style={{ marginTop: 30, textAlign: "center" }}>
          <Spin />
          <div style={{ margin: "12px 0 14px", color: "#595959" }}>正在自动登录…</div>
          <Button onClick={cancelAutoLogin}>取消</Button>
        </div>
      ) : (
        <Form form={form} layout="vertical" onFinish={onFinish} requiredMark={false} style={{ width: 300, marginTop: 22 }}>
          <Form.Item name="username" label="账号（手机号）" rules={[{ required: true, message: "请输入账号" }]} style={{ marginBottom: 14 }}>
            <AutoComplete
              onChange={(v) => {
                // 值未变化 → 不动；变化（含清空）→ 清密码，再按已存凭据尝试预填。
                // 不以历史清单为门槛：被"退出"的账号（密码仍保留）重新输入也能带出密码
                const u = v.trim();
                if (u === (filledUserRef.current ?? "")) return;
                // 只清"程序预填且未被改动"的密码；手输内容一律保留
                const cur = (form.getFieldValue("password") as string | undefined) ?? "";
                const wasPrefilled = filledPwdRef.current !== null && cur === filledPwdRef.current;
                filledUserRef.current = null;
                if (wasPrefilled) {
                  form.setFieldValue("password", "");
                  filledPwdRef.current = null;
                  pwdEditedRef.current = false;
                }
                if (u && rememberPwd) {
                  api
                    .authGetSaved(u)
                    .then((p) => {
                      if (!p) return;
                      // 查询在途期间用户可能又改了账号：回读当前用户名，已变则丢弃
                      const curUser = ((form.getFieldValue("username") as string | undefined) ?? "").trim();
                      if (curUser !== u) return;
                      // 同理：不拿新账号的存档密码覆盖用户手输的内容。
                      // wasPrefilled 是闭包旧值，这里必须按到达时刻的现值重判
                      const now = (form.getFieldValue("password") as string | undefined) ?? "";
                      const stillPrefilled = filledPwdRef.current !== null && now === filledPwdRef.current;
                      if (pwdEditedRef.current || (now && !stillPrefilled)) return;
                      form.setFieldValue("password", p);
                      filledUserRef.current = u;
                      filledPwdRef.current = p;
                      pwdEditedRef.current = false;
                    })
                    .catch(() => {});
                }
              }}
              options={accounts.map((r) => ({
                value: r.user,
                label: (
                  <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
                    <span>{r.officialId ? `${r.officialId}（${r.user}）` : r.user}</span>
                    <Button
                      type="text"
                      size="small"
                      danger
                      icon={<DeleteOutlined />}
                      style={{ width: 22, height: 22, marginRight: -6 }}
                      onClick={(e) => removeAccount(r.user, e)}
                    />
                  </div>
                ),
              }))}
              filterOption={(input, option) => {
                // 输入已与某历史完全一致时，隐藏这条"自己"，不再重复下拉
                const i = input.trim();
                const v = option?.value as string;
                if (!i) return true;
                return v !== i && v.includes(i);
              }}
            >
              <Input placeholder="手机号" autoFocus />
            </AutoComplete>
          </Form.Item>
          <Form.Item name="password" label="密码" rules={[{ required: true, message: "请输入密码" }]} style={{ marginBottom: 12 }}>
            <Input.Password placeholder="密码" id="login-password" onChange={() => { pwdEditedRef.current = true; }} />
          </Form.Item>
          <Form.Item style={{ marginBottom: 16 }}>
            <Space size={16}>
              <Checkbox checked={rememberPwd} onChange={(e) => toggleRememberPwd(e.target.checked)}>
                记住密码
              </Checkbox>
              <Checkbox
                checked={autoLogin}
                disabled={!rememberPwd}
                onChange={(e) => toggleAutoLogin(e.target.checked)}
              >
                自动登录
              </Checkbox>
            </Space>
          </Form.Item>
          <Button type="primary" htmlType="submit" block loading={loading}>
            登录
          </Button>
          {reloginMode && (
            <Button type="text" block style={{ marginTop: 8 }} onClick={() => setReloginMode(false)}>
              返回（保持当前账号）
            </Button>
          )}
        </Form>
      )}
    </div>
  );
}
