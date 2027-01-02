const owner = process.env.CITO_TEST_OWNER_PID;
const pid = Number(owner);
if (/^[0-9]{1,10}$/.test(owner ?? '') && pid > 0 && pid <= 0x7fff_ffff) {
  setInterval(() => {
    try {
      process.kill(pid, 0);
    } catch (error) {
      if (error.code === 'ESRCH') process.exit(0);
    }
  }, 500).unref();
}
