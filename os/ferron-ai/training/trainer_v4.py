def fast(src):
    begin = src.index("        losses = []")
    end = src.index('        print("Epoch"', begin)
    src = src[:begin] + "        losses = train_epoch(model, examples, opt, scaler, epoch, tok.pad_token_id)\n" + src[end:]
    src = src.replace("    best = -1", """    from fast_v4 import train_epoch
    scaler = torch.amp.GradScaler("cuda", init_scale=1024)
    best = -1""")
    src = src.replace("            x = tensor(prompt)", """            if len(report) % 10 == 0:
                print("Evaluating", len(report), "/", len(valid))
            x = tensor(prompt)""")
    src = src.replace('        shutil.make_archive(str(out), "zip", out)', """        shutil.make_archive(str(out), "zip", out)
        print("Checkpoint ready:", str(out)+".zip")""")
    return src
